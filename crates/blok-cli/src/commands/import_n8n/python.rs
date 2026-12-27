//! A Code node in Python: the same code in a Python handler, over `files/python.py`, which gives it
//! the names of both of n8n's Pythons (`_items` and `_item`, `_input`, `_json` and `_("Step")`).
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use regex::Regex;
use serde_json::json;

use super::export::Node;
use super::js::Js;
use super::made::{Code, Made, Shape};
use crate::isolation_imports::PYTHON_STDLIB;

/// The names `files/python.py` gives to the code.
const NAMES: &[&str] = &[
    "_",
    "_node",
    "_input",
    "_items",
    "_item",
    "_json",
    "_itemIndex",
];
/// What n8n gave to code and `files/python.py` does not.
const ABSENT: &[&str] = &[
    "_now",
    "_today",
    "_env",
    "_vars",
    "_secrets",
    "_getWorkflowStaticData",
    "_jmespath",
    "_workflow",
    "_execution",
    "_prevNode",
    "_runIndex",
    "_query",
];
/// Packages whose name on `PyPI` is not the one the code imports.
const PACKAGES: &[(&str, &str)] = &[
    ("PIL", "pillow"),
    ("bs4", "beautifulsoup4"),
    ("cv2", "opencv-python-headless"),
    ("dateutil", "python-dateutil"),
    ("docx", "python-docx"),
    ("dotenv", "python-dotenv"),
    ("fitz", "pymupdf"),
    ("jwt", "pyjwt"),
    ("sklearn", "scikit-learn"),
    ("yaml", "pyyaml"),
];
/// Only in the Python that ran inside a browser's engine.
const OF_PYODIDE: &[&str] = &["micropip", "pyodide", "js"];

/// A person's code, and whether it runs once for each item.
#[derive(Debug, Clone, Default)]
pub(super) struct Python {
    source: String,
    each: bool,
}

pub(super) fn translate(node: &Node) -> Made {
    let source = ["pythonCode", "code"]
        .iter()
        .map(|name| node.word(name))
        .find(|code| !code.is_empty())
        .unwrap_or_default();
    let python = Python {
        source: source.trim_end().to_owned(),
        each: node.word("mode") == "runOnceForEachItem",
    };
    let mut js = Js::default();
    let words = words(source);
    js.steps = steps(source);
    for name in ABSENT.iter().filter(|name| words.contains(**name)) {
        js.pending
            .insert(format!("{name}, which BLOK does not give to Python code"));
    }
    let mut review = vec!["a person's own code: read it once".to_owned()];
    let packages: Vec<&str> = python.packages().into_values().collect();
    if !packages.is_empty() {
        review.push(format!(
            "it imports {}: `pip install -r requirements.txt`, and pin the versions there",
            packages.join(", ")
        ));
    }
    let mut code = Code::new("python", Vec::new(), js);
    code.errors.push("code_failed");
    code.python = Some(python);
    Made {
        shape: Shape::Step(Box::new(code)),
        outputs: vec!["items".to_owned()],
        review,
        ..Made::default()
    }
}

/// Every name the code writes.
fn words(source: &str) -> BTreeSet<&str> {
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    source.split(|c: char| !is_word(c)).collect()
}

/// The steps the code names: `_("Step")` and `_node["Step"]`.
fn steps(source: &str) -> BTreeSet<String> {
    let named = r#"(?:(?:^|[^\w])_\(|_node\[)\s*(?:"([^"\n]+)"|'([^'\n]+)')"#;
    let Ok(named) = Regex::new(named) else {
        return BTreeSet::new();
    };
    let of = |found: regex::Captures<'_>| {
        let name = found.get(1).or_else(|| found.get(2))?;
        Some(name.as_str().to_owned())
    };
    named.captures_iter(source).filter_map(of).collect()
}

impl Python {
    /// What it imports that Python does not bring: the name in the code, and the package's.
    pub(super) fn packages(&self) -> BTreeMap<&str, &str> {
        let mut found = BTreeMap::new();
        let known = |name: &str| {
            PYTHON_STDLIB.split_whitespace().any(|own| own == name) || OF_PYODIDE.contains(&name)
        };
        for line in self.source.lines().map(str::trim_start) {
            let names: Vec<&str> = if let Some(rest) = line.strip_prefix("import ") {
                rest.split(',').collect()
            } else if let Some(rest) = line.strip_prefix("from ") {
                rest.split(" import").take(1).collect()
            } else {
                continue;
            };
            for name in names {
                let first = name.trim().split(['.', ' ', '#', ';']).next();
                let first = first.unwrap_or_default();
                if first.is_empty() || known(first) {
                    continue;
                }
                let own = PACKAGES.iter().find(|(import, _)| *import == first);
                found.insert(first, own.map_or(first, |(_, package)| package));
            }
        }
        found
    }

    /// The handler's file, for a step in `nodes/v1/<workflow>/<step>/`.
    pub(super) fn handler(&self, about: &str, options: &[(&'static str, String)]) -> String {
        let mut out = String::new();
        for line in about.lines() {
            let _ = writeln!(out, "# {line}");
        }
        out.push_str("from ...n8n.python.python import code\n\nOPTIONS = {\n");
        for (name, value) in options {
            // Texts and lists of texts are the same in both languages.
            let value = match value.as_str() {
                "true" => "True",
                "false" => "False",
                other => other,
            };
            let _ = writeln!(out, "    \"{name}\": {value},");
        }
        let words = words(&self.source);
        let names: Vec<&str> = NAMES
            .iter()
            .copied()
            .filter(|name| words.contains(name))
            .collect();
        let kind = if words.contains("await") {
            "async def"
        } else {
            "def"
        };
        let _ = writeln!(out, "}}\n\n\n{kind} step({}):", names.join(", "));
        out.push_str(&inside(&self.source));
        let each = if self.each { "True" } else { "False" };
        let _ = write!(
            out,
            "\n\ndef execute(input, ctx):\n    return code(OPTIONS, {each}, step, input)\n"
        );
        out
    }

    pub(super) fn contract_packages(&self) -> serde_json::Map<String, serde_json::Value> {
        let names = self.packages().into_keys();
        names.map(|name| (name.to_owned(), json!("*"))).collect()
    }
}

/// The code as the body of a function. The lines of a text of several lines stay as they are.
fn inside(source: &str) -> String {
    let mut out = String::new();
    let mut text: Option<&str> = None;
    let mut says = false;
    for line in source.lines() {
        if text.is_none() && !line.trim().is_empty() {
            out.push_str("    ");
            says |= !line.trim_start().starts_with('#');
        }
        out.push_str(line);
        out.push('\n');
        text = still_open(line, text);
    }
    if !says {
        out.push_str("    return []\n");
    }
    out
}

/// The three quotes of the text that goes on after this line.
fn still_open<'a>(line: &str, mut open: Option<&'a str>) -> Option<&'a str> {
    let mut rest = line;
    let mut short: Option<char> = None;
    while let Some(c) = rest.chars().next() {
        let mut step = c.len_utf8();
        if c == '\\' {
            step += rest.chars().nth(1).map_or(0, char::len_utf8);
        } else if let Some(quotes) = open {
            if rest.starts_with(quotes) {
                open = None;
                step = 3;
            }
        } else if let Some(quote) = short {
            if c == quote {
                short = None;
            }
        } else if c == '#' {
            return None;
        } else if rest.starts_with("\"\"\"") {
            open = Some("\"\"\"");
            step = 3;
        } else if rest.starts_with("'''") {
            open = Some("'''");
            step = 3;
        } else if matches!(c, '"' | '\'') {
            short = Some(c);
        }
        rest = rest.get(step..).unwrap_or_default();
    }
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    fn python(source: &str) -> Python {
        Python {
            source: source.to_owned(),
            each: false,
        }
    }

    #[test]
    fn a_text_of_several_lines_keeps_its_lines() {
        let source = "x = \"\"\"a\n  b # \\\"\"\"\nc\"\"\"\nreturn [{\"x\": x}] # it's";
        let made = inside(source);
        let want = "    x = \"\"\"a\n  b # \\\"\"\"\nc\"\"\"\n    return [{\"x\": x}] # it's\n";
        assert_eq!(made, want);
        assert_eq!(inside("# nothing"), "    # nothing\n    return []\n");
    }

    #[test]
    fn what_it_imports_and_the_steps_it_reads_are_found() {
        let code = python(
            "import json, numpy as np\nfrom sklearn.cluster import KMeans\ntry:\n  import micropip\nexcept ImportError:\n  pass",
        );
        let found: Vec<_> = code.packages().into_iter().collect();
        assert_eq!(found, [("numpy", "numpy"), ("sklearn", "scikit-learn")]);
        let read = steps("a = _('One').first()\nb = _node[\"Two\"].json\nc = f_(\"no\")");
        assert_eq!(read.into_iter().collect::<Vec<_>>(), ["One", "Two"]);
    }
}
