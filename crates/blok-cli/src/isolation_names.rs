//! Names two files give to the whole worker (BLOK-658). PHP and Elixir have one table of functions,
//! classes and modules per process, and every node of the language runs in that process: the second
//! file to declare a name fails when it loads. Each node's own test never sees it, since it runs
//! alone, so `blokctl check` says it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

use crate::isolation_imports::{line_at, regex};

static PHP_NAMESPACE: LazyLock<Regex> = LazyLock::new(|| regex(r"(?m)^namespace\s+([\w\\]+)"));
static PHP_NAME: LazyLock<Regex> = LazyLock::new(|| {
    regex(
        r"(?m)^(?:(?:abstract|final|readonly)\s+)*(function|class|interface|trait|enum)\s+&?(\w+)",
    )
});
static ELIXIR_NAME: LazyLock<Regex> = LazyLock::new(|| regex(r"(?m)^defmodule\s+([\w.]+)"));

/// A name as its language compares it, as people write it, and the line that declares it.
type Declared = (String, String, usize);

fn declared(ext: &str, src: &str) -> Vec<Declared> {
    let captures = |found: &Regex| {
        let all = found.captures_iter(src).filter_map(|cap| {
            let last = cap.len() - 1;
            let name = cap.get(last)?;
            Some((
                cap.get(1)?.as_str().to_owned(),
                name.as_str().to_owned(),
                line_at(src, name.start()),
            ))
        });
        all.collect::<Vec<_>>()
    };
    if matches!(ext, "ex" | "exs") {
        let all = captures(&ELIXIR_NAME).into_iter();
        return all
            .map(|(_, name, line)| (name.clone(), name, line))
            .collect();
    }
    let space = PHP_NAMESPACE.captures(src).and_then(|cap| cap.get(1));
    let space = space.map_or_else(String::new, |space| format!("{}\\", space.as_str()));
    let all = captures(&PHP_NAME).into_iter();
    all.map(|(kind, name, line)| {
        let is_function = kind == "function";
        let shown = format!("{space}{name}{}", if is_function { "()" } else { "" });
        // PHP compares both without case, and keeps functions apart from classes.
        (shown.to_lowercase(), shown, line)
    })
    .collect()
}

/// One line per name declared again: `nodes/v1/b/b.php:3: declares rate(), ..`.
pub fn repeated_names(files: &[PathBuf], rel: impl Fn(&Path) -> String) -> Vec<String> {
    let mut first: BTreeMap<(bool, String), (&Path, usize)> = BTreeMap::new();
    let mut problems = Vec::new();
    for file in files {
        let ext = file.extension().and_then(|e| e.to_str()).unwrap_or("");
        let is_php = ext == "php";
        if !is_php && !matches!(ext, "ex" | "exs") {
            continue;
        }
        let src = std::fs::read_to_string(file).unwrap_or_default();
        for (key, name, line) in declared(ext, &src) {
            let Some((other, at)) = first.get(&(is_php, key.clone())) else {
                first.insert((is_php, key), (file, line));
                continue;
            };
            if other == file {
                continue;
            }
            let (lang, fix) = if is_php {
                ("PHP", "give each file its own namespace")
            } else {
                ("Elixir", "name each module after its node")
            };
            problems.push(format!(
                "{}:{line}: declares {name}, which {}:{at} declares too. Every {lang} node runs in \
                 one worker, where the second one fails: {fix}",
                rel(file),
                rel(other)
            ));
        }
    }
    problems
}
