//! The nodes that look past the items they get: what earlier runs saw, two lists side by side,
//! the names of fields, and what is inside a file.
use std::path::Path;

use blok_domain::BlokError;
use serde_json::Value;

use super::export::Node;
use super::js::{Js, literal, wrap};
use super::made::{Arg, Code, Made, Shape};
use super::own::{Translated, object, one};
use super::{Files, Translated as Done};
use crate::commands::migrate::next_migration;

/// The table of what earlier runs saw.
const SEEN: &str = "n8n_seen";
/// What a zip opens to when nobody named it.
const PREFIX: &str = "file_";

/// Translates a node this file knows; `None` for the others.
pub(super) fn translate(node: &Node) -> Option<Translated> {
    let does = node.word("operation");
    Some(match node.kind.as_str() {
        "removeDuplicates" if does == "removeItemsSeenInPreviousExecutions" => unseen(node),
        "removeDuplicates" if does == "clearDeduplicationHistory" => Ok(forgotten(node)),
        "compareDatasets" => compared(node),
        "renameKeys" => Ok(renamed(node)),
        "compression" if matches!(does, "" | "decompress") => Ok(unpacked(node)),
        _ => return None,
    })
}

fn made(code: Code, outputs: &[&str]) -> Made {
    let mut code = code;
    code.outputs = outputs.iter().map(|s| (*s).to_owned()).collect();
    Made {
        outputs: code.outputs.clone(),
        shape: Shape::Step(Box::new(code)),
        ..Made::default()
    }
}

/// A step that keeps something in the tables of [`migrate`].
fn keeping(make: &'static str, args: Vec<Arg>, js: Js, outputs: &[&str]) -> Made {
    let mut code = Code::new(make, args, js);
    code.database = Some("db");
    code.errors = vec![
        "sql_constraint_failed",
        "sql_invalid_value",
        "store_sql_error",
    ];
    Made {
        became: format!("the table `{SEEN}` of the project's database"),
        ..made(code, outputs)
    }
}

/// Whose memory it is: of the step, or of every such step of the workflow.
fn shared(node: &Node) -> Vec<(&'static str, String)> {
    let whole = node.word("options.scope") == "workflow";
    whole
        .then(|| ("shared", "true".to_owned()))
        .into_iter()
        .collect()
}

fn unseen(node: &Node) -> Translated {
    let mut how = shared(node);
    let path = match node.word("logic") {
        "" | "removeItemsWithAlreadySeenKeyValues" => "dedupeValue",
        "removeItemsUpToStoredIncrementalKey" => {
            how.push(("by", literal("number")));
            "incrementalDedupeValue"
        }
        "removeItemsUpToStoredDate" => {
            how.push(("by", literal("date")));
            "dateDedupeValue"
        }
        other => return Err(format!("the way \"{other}\" of knowing what was seen")),
    };
    match node.param("options.historySize") {
        Value::Null => {}
        Value::Number(size) => how.push(("size", size.to_string())),
        _ => return Err("how much it remembers is chosen when the step runs: write it".to_owned()),
    }
    let mut js = Js::default();
    let value = js.value(node.param(path));
    let args = vec![Arg::Plain(object(&how)), Arg::Scoped(value)];
    let mut out = keeping("unseen", args, js, &["items", "seen"]);
    out.review.push(
        "it remembers only from now on: what n8n saw before stays there, so its first run takes everything as new".to_owned(),
    );
    Ok(out)
}

fn forgotten(node: &Node) -> Made {
    let args = vec![Arg::Plain(object(&shared(node)))];
    keeping("forgotten", args, Js::default(), &["items"])
}

/// The names in a text with commas, as a list.
fn names(node: &Node, path: &str) -> Result<Option<String>, String> {
    let text = node.word(path);
    if text.starts_with('=') {
        return Err(format!("\"{path}\" is chosen when the step runs: write it"));
    }
    let all: Vec<String> = text
        .split(',')
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(literal)
        .collect();
    Ok((!all.is_empty()).then(|| wrap("[", &all, "]")))
}

fn compared(node: &Node) -> Translated {
    let pairs = node.param("mergeByFields.values").as_array();
    let pairs: Vec<String> = pairs
        .into_iter()
        .flatten()
        .map(|one| {
            let name = |of: &str| literal(one[of].as_str().unwrap_or(""));
            format!("[{}, {}]", name("field1"), name("field2"))
        })
        .collect();
    if pairs.is_empty() {
        return Err("no field says which items are the same".to_owned());
    }
    let mixed = node.word("resolve") == "mix";
    let second = matches!(
        (node.word("resolve"), node.word("preferWhenMix")),
        ("preferInput2", _) | ("mix", "input2")
    );
    let take = match node.word("resolve") {
        "" if node.version < 2.3 => "second",
        "" | "includeBoth" => "both",
        _ if second => "second",
        "preferInput1" | "mix" => "first",
        other => return Err(format!("the way \"{other}\" of telling two items apart")),
    };
    let mut how = vec![("fields", wrap("[", &pairs, "]")), ("take", literal(take))];
    if mixed && let Some(except) = names(node, "exceptWhenMix")? {
        how.push(("except", except));
    }
    if let Some(skip) = names(node, "options.skipFields")? {
        how.push(("skip", skip));
    }
    for (name, on, value) in [
        ("loose", node.is_on("fuzzyCompare"), "true"),
        (
            "every",
            node.word("options.multipleMatches") == "all",
            "true",
        ),
        ("dots", node.is_on("options.disableDotNotation"), "false"),
    ] {
        if on {
            how.push((name, value.to_owned()));
        }
    }
    if node.version < 2.0 {
        how.push(("names", "[\"input1\", \"input2\"]".to_owned()));
    }
    let mut code = Code::new("compared", vec![Arg::Plain(object(&how))], Js::default());
    code.many_inputs = true;
    Ok(made(
        code,
        &["onlyFirst", "same", "different", "onlySecond"],
    ))
}

fn renamed(node: &Node) -> Made {
    let mut js = Js::default();
    let list = |path: &str| node.param(path).as_array().cloned().unwrap_or_default();
    let keys: Vec<String> = list("keys.key")
        .iter()
        .map(|k| {
            format!(
                "[{}, {}]",
                js.value(&k["currentKey"]),
                js.value(&k["newKey"])
            )
        })
        .collect();
    let mut how = vec![("keys", wrap("[", &keys, "]"))];
    let patterns: Vec<String> = list("additionalOptions.regexReplacement.replacements")
        .iter()
        .map(|p| {
            let mut one = vec![
                ("search", js.value(&p["searchRegex"])),
                ("by", js.value(&p["replaceRegex"])),
            ];
            if p["options"]["caseInsensitive"] == true {
                one.push(("anyCase", "true".to_owned()));
            }
            if p["options"]["depth"].is_number() {
                one.push(("deep", js.value(&p["options"]["depth"])));
            }
            object(&one)
        })
        .collect();
    if !patterns.is_empty() {
        how.push(("patterns", wrap("[", &patterns, "]")));
    }
    one("renaming", vec![Arg::Scoped(object(&how))], js)
}

fn unpacked(node: &Node) -> Made {
    let mut js = Js::default();
    js.helpers.insert("list".to_owned());
    let mut given = |path: &str, usual: &str| match node.param(path) {
        Value::Null => literal(usual),
        value => js.value(value),
    };
    let how = [
        (
            "names",
            format!("list({})", given("binaryPropertyName", "data")),
        ),
        ("prefix", given("outputPrefix", PREFIX)),
    ];
    one("unpacked", vec![Arg::Scoped(object(&how))], js)
}

/// The tables of what earlier runs saw, unless an import before this one made them.
pub(super) fn migrate(files: &Files<'_>, dir: &Path, done: &[Done]) -> Result<(), BlokError> {
    let keeps = |code: Code| matches!(code.make, "unseen" | "forgotten");
    let needed = done
        .iter()
        .any(|one| one.handlers().into_values().any(keeps));
    let ends = format!("_{SEEN}.sql");
    let list = std::fs::read_dir(dir.join("migrations"));
    let mut names = list.into_iter().flatten().flatten().map(|f| f.file_name());
    if !needed || names.any(|n| n.to_string_lossy().ends_with(&ends)) {
        return Ok(());
    }
    let name = next_migration(dir, SEEN)?;
    let body = "-- What the steps brought from n8n (Remove Duplicates) saw in earlier runs: each value once, with the run that\n-- had it first, and the highest number or date so far.\nCREATE TABLE n8n_seen (\n  place TEXT NOT NULL,\n  item TEXT NOT NULL,\n  run TEXT NOT NULL,\n  at BIGINT NOT NULL,\n  PRIMARY KEY (place, item)\n);\nCREATE INDEX n8n_seen_at ON n8n_seen (place, at);\nCREATE TABLE n8n_highest (\n  place TEXT PRIMARY KEY,\n  run TEXT NOT NULL,\n  value DOUBLE PRECISION NOT NULL,\n  before DOUBLE PRECISION\n);\n";
    files.write(&format!("migrations/{name}.sql"), body)
}
