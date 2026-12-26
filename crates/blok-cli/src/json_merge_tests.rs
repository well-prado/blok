use serde_json::{Value, json};

use super::*;

const FILE: &str = r#"{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "caf\u00e9",

  "x-mine": [1, 2,
             3],
  "trigger": { "http": { "method": "POST", "path": "/a" } },
  "steps": [
    { "name": "one", "node": "a@1", "inputs": { "n": 1.0, "s":  "x" } },

    {
      "name": "two",
      "node": "b@1"
    }
  ],
  "result": {}
}
"#;

/// `FILE` after `change`, sent as a browser sends it: keys in order of the alphabet, no spaces.
fn after(change: impl Fn(&mut Value)) -> String {
    let mut value: Value = serde_json::from_str(FILE).unwrap();
    change(&mut value);
    let merged = merge(FILE, &value.to_string()).unwrap();
    let read: Value = serde_json::from_str(&merged).unwrap();
    assert!(same(&read, &value), "{merged}");
    merged
}

fn swapped(from: &str, to: &str) -> String {
    assert_eq!(FILE.matches(from).count(), 1, "{from}");
    FILE.replace(from, to)
}

#[test]
fn nothing_changed_is_the_same_file() {
    assert_eq!(after(|_| {}), FILE);
    let sent = FILE.replace("1.0", "1").replace("\\u00e9", "é");
    assert_eq!(merge(FILE, &sent).unwrap(), FILE);
    let big = r#"{ "id": 12345678901234567890 }"#;
    assert_eq!(merge(big, r#"{"id":12345678901234567000}"#).unwrap(), big);
}

#[test]
fn one_field_changes_alone() {
    let path = after(|v| v["trigger"]["http"]["path"] = json!("/b"));
    assert_eq!(path, swapped("\"/a\"", "\"/b\""));
    let input = after(|v| v["steps"][0]["inputs"]["s"] = json!({ "a": [true] }));
    assert_eq!(input, swapped("\"x\" }", "{ \"a\": [true] } }"));
    let number = after(|v| v["x-mine"][1] = json!(9));
    assert_eq!(number, swapped("[1, 2,", "[1, 9,"));
    let renamed = after(|v| v["steps"][1]["name"] = json!("deux"));
    assert_eq!(renamed, swapped("\"two\"", "\"deux\""));
}

#[test]
fn a_field_comes_and_goes_where_it_belongs() {
    let gone = after(|v| drop(v["steps"][0]["inputs"].as_object_mut().unwrap().remove("n")));
    assert_eq!(gone, swapped("\"n\": 1.0, ", ""));
    let empty = after(|v| v["trigger"] = json!({}));
    assert_eq!(
        empty,
        swapped(
            "{ \"http\": { \"method\": \"POST\", \"path\": \"/a\" } }",
            "{}"
        )
    );
    let one = r#"{ "a": 1, "c": 3 }"#;
    let more = merge(one, r#"{"a":1,"b":2,"c":3,"d":4}"#).unwrap();
    assert_eq!(more, r#"{ "a": 1, "b": 2, "c": 3, "d": 4 }"#);
    let twice = r#"{ "a": 1, "a": 2, "b": 3 }"#;
    assert_eq!(
        merge(twice, r#"{"a":4,"b":3}"#).unwrap(),
        r#"{ "a": 1, "a": 4, "b": 3 }"#
    );
    assert_eq!(merge(twice, r#"{"b":3}"#).unwrap(), r#"{ "b": 3 }"#);
}

#[test]
fn a_step_is_added_moved_and_taken_out() {
    let list = |v: &mut Value| std::mem::take(v["steps"].as_array_mut().unwrap());
    let added = after(|v| {
        let new = json!({ "name": "mid", "node": "c@1", "inputs": {} });
        v["steps"].as_array_mut().unwrap().insert(1, new);
    });
    let written = "    { \"inputs\": {}, \"name\": \"mid\", \"node\": \"c@1\" },\n    {\n";
    assert_eq!(added, swapped("\n    {\n", written));
    let taken = after(|v| drop(v["steps"].as_array_mut().unwrap().remove(1)));
    assert_eq!(
        taken,
        swapped(
            ",\n\n    {\n      \"name\": \"two\",\n      \"node\": \"b@1\"\n    }",
            ""
        )
    );
    let moved = after(|v| {
        let mut steps = list(v);
        steps.swap(0, 1);
        v["steps"] = json!(steps);
    });
    let (one, two) = (
        "{ \"name\": \"one\", \"node\": \"a@1\", \"inputs\": { \"n\": 1.0, \"s\":  \"x\" } }",
        "{\n      \"name\": \"two\",\n      \"node\": \"b@1\"\n    }",
    );
    assert_eq!(
        moved,
        swapped(
            &format!("{one},\n\n    {two}"),
            &format!("{two},\n    {one}")
        )
    );
}

#[test]
fn what_is_new_is_written_the_way_the_file_is() {
    let open = "{\r\n\t\"a\": {\r\n\t\t\"b\": 1\r\n\t}\r\n}\r\n";
    let merged = merge(open, r#"{"a":{"b":1},"c":{"d":[1,{"e":2}],"f":[]}}"#).unwrap();
    let expected = "{\r\n\t\"a\": {\r\n\t\t\"b\": 1\r\n\t},\r\n\t\"c\": {\r\n\t\t\"d\": [\r\n\t\t\t1,\r\n\t\t\t{\r\n\t\t\t\t\"e\": 2\r\n\t\t\t}\r\n\t\t],\r\n\t\t\"f\": []\r\n\t}\r\n}\r\n";
    assert_eq!(merged, expected);
    let tight = r#"{"a":{"b":1}}"#;
    assert_eq!(
        merge(tight, r#"{"a":{"b":1},"c":{"d":2}}"#).unwrap(),
        r#"{"a":{"b":1},"c":{"d":2}}"#
    );
    let long = "x".repeat(120);
    let merged = merge(
        "{\n  \"a\": { \"b\": 1 }\n}",
        &format!(r#"{{"a":{{"b":1,"c":{{"d":"{long}"}}}}}}"#),
    );
    assert_eq!(
        merged.unwrap(),
        format!("{{\n  \"a\": {{ \"b\": 1, \"c\": {{\n    \"d\": \"{long}\"\n  }} }}\n}}")
    );
    assert!(merge("{", "{}").is_err() && merge("{}", "{").is_err());
}

fn workflow_files(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let (path, name) = (entry.path(), entry.file_name());
        let skipped = ["target", "node_modules", ".git"]
            .iter()
            .any(|s| name == *s);
        if path.is_dir() && !skipped {
            workflow_files(&path, found);
        } else if path.extension().is_some_and(|e| e == "json")
            && path
                .components()
                .any(|part| part.as_os_str() == "workflows")
        {
            found.push(path);
        }
    }
}

/// Every value with nothing in it, by its place in the text and its JSON pointer.
fn leaves(node: &Node, at: &str, found: &mut Vec<(Range<usize>, String)>) {
    if node.items().is_empty() {
        found.push((node.span.clone(), at.to_owned()));
    }
    for (index, item) in node.items().iter().enumerate() {
        let part = match node.kind {
            Kind::Array(_) => index.to_string(),
            _ => item.key.replace('~', "~0").replace('/', "~1"),
        };
        leaves(&item.node, &format!("{at}/{part}"), found);
    }
}

/// Every workflow of this repository, or of the folders in `BLOK_WORKFLOW_ROOTS` (`a:b`): saved
/// with no change it is the same file, and with one value changed only that value's bytes differ.
#[test]
fn every_workflow_we_have_is_saved_without_a_scratch() {
    let own = concat!(env!("CARGO_MANIFEST_DIR"), "/../..").to_owned();
    let roots = std::env::var("BLOK_WORKFLOW_ROOTS").unwrap_or(own);
    let mut files = Vec::new();
    for root in std::env::split_paths(&roots) {
        workflow_files(&root, &mut files);
    }
    let (mut read, mut changed) = (0, 0);
    for file in &files {
        let text = std::fs::read_to_string(file).unwrap();
        let Ok(value) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        read += 1;
        assert_eq!(merge(&text, &value.to_string()).unwrap(), text, "{file:?}");
        let mut found = Vec::new();
        leaves(&Node::read(&text), "", &mut found);
        // A few of each file, spread over it: the whole of a large one takes minutes.
        for (span, at) in found.iter().step_by(found.len().div_ceil(12).max(1)) {
            let mut other = value.clone();
            *other.pointer_mut(at).unwrap() = json!("changed~here");
            let expected = format!(
                "{}\"changed~here\"{}",
                &text[..span.start],
                &text[span.end..]
            );
            let merged = merge(&text, &other.to_string()).unwrap();
            assert_eq!(merged, expected, "{file:?} {at}");
            changed += 1;
        }
    }
    println!("{read} workflows, {changed} changes");
    assert!(read > 50, "only {read} workflows in {roots}");
}
