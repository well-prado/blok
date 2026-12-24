//! `.env.local`: the variables `blokctl cloud vars pull` brings from BLOK Cloud, for `blokctl dev`.
//!
//! Only `dev` reads the file, and only to fill the names a workflow may read (`BLOK_PUBLIC_*` and
//! `blok.json` `"env"`) that the process does not set. `serve`, `check` and `test` see the process
//! alone, so a file left on a machine never changes a release or a test.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;

use blok_domain::BlokError;

/// The file, at the project's root (`cloud deploy` never uploads an `.env*`).
pub const FILE: &str = ".env.local";

static LOCAL: OnceLock<BTreeMap<String, String>> = OnceLock::new();

/// Reads the project's `.env.local` once, for [`vars`]: `blokctl dev` calls it as it starts.
pub fn load(project_dir: &Path) {
    if let Ok(text) = std::fs::read_to_string(project_dir.join(FILE)) {
        let _ = LOCAL.set(parse(&text));
    }
}

/// The process's variables over the ones of the loaded file.
pub fn vars() -> BTreeMap<String, String> {
    let mut all = LOCAL.get().cloned().unwrap_or_default();
    all.extend(std::env::vars());
    all
}

/// `NAME` of a `NAME=value` line (`export ` allowed), with what follows the `=`.
fn assignment(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_start();
    let (name, value) = line
        .strip_prefix("export ")
        .unwrap_or(line)
        .split_once('=')?;
    let name = name.trim();
    let mut chars = name.chars();
    let first = chars.next()?;
    let valid = (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_');
    valid.then_some((name, value.trim()))
}

fn parse(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(assignment)
        .map(|(name, value)| (name.to_owned(), unquote(value)))
        .collect()
}

/// `"a\nb"` with its escapes, `'as is'`, or plain text up to a ` #` comment.
fn unquote(value: &str) -> String {
    if let Some(rest) = value.strip_prefix('\'') {
        return rest.split('\'').next().unwrap_or_default().to_owned();
    }
    let Some(rest) = value.strip_prefix('"') else {
        let plain = value.split(" #").next().unwrap_or_default();
        return plain.trim_end().to_owned();
    };
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some(other) => out.push(other),
                None => {}
            },
            c => out.push(c),
        }
    }
    out
}

fn quote(value: &str) -> String {
    let plain = value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_-./:@%+,=&?".contains(c));
    if plain {
        return value.to_owned();
    }
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r");
    format!("\"{escaped}\"")
}

/// `text` with each of `values` in it: a line that sets the name already is replaced where it
/// stands, a new name goes at the end, and every other line stays as the developer left it.
fn merged(text: &str, values: &BTreeMap<String, String>) -> String {
    let mut left = values.clone();
    let mut lines: Vec<String> = text
        .lines()
        .map(|line| {
            assignment(line)
                .and_then(|(name, _)| Some((name, values.get(name)?)))
                .map_or_else(
                    || line.to_owned(),
                    |(name, value)| {
                        left.remove(name);
                        format!("{name}={}", quote(value))
                    },
                )
        })
        .collect();
    lines.extend(left.iter().map(|(name, v)| format!("{name}={}", quote(v))));
    lines.push(String::new());
    lines.join("\n")
}

/// Writes the values into `file` (see [`merged`]) and keeps the project's own out of git.
pub fn write(
    project_dir: &Path,
    file: &Path,
    values: &BTreeMap<String, String>,
) -> Result<(), BlokError> {
    let path = project_dir.join(file);
    let failed = |what: &str, e: &std::io::Error| {
        BlokError::invalid_input(format!("{what}: {e}"), "cli.cloud")
    };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(failed(&format!("read {}", file.display()), &e)),
    };
    std::fs::write(&path, merged(&text, values))
        .map_err(|e| failed(&format!("write {}", file.display()), &e))?;
    if file != Path::new(FILE) {
        return Ok(());
    }
    let ignore = project_dir.join(".gitignore");
    let mut lines = std::fs::read_to_string(&ignore).unwrap_or_default();
    let known = [FILE, "/.env.local", ".env*", ".env.*", "*.local"];
    if lines.lines().any(|l| known.contains(&l.trim())) {
        return Ok(());
    }
    if !lines.is_empty() && !lines.ends_with('\n') {
        lines.push('\n');
    }
    lines.push_str(".env.local\n");
    std::fs::write(&ignore, lines).map_err(|e| failed("write .gitignore", &e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn what_is_written_reads_back_the_same() {
        let values = map(&[
            ("URL", "https://a.example/x?y=1&z=2"),
            ("TEXT", "two words # not a comment"),
            ("QUOTES", r#"{"a":"b\\c"}"#),
            ("KEY", "line one\r\nline two\n"),
            ("EMPTY", ""),
            ("DOLLAR", "$HOME 'x'"),
        ]);
        assert_eq!(parse(&merged("", &values)), values);
    }

    #[test]
    fn hand_written_lines_are_read_and_kept() {
        let text = "# mine\nexport A=1 # note\nB='x \"y\"'\nnot a line\n1C=no\n";
        assert_eq!(parse(text), map(&[("A", "1"), ("B", "x \"y\"")]));
        let out = merged(text, &map(&[("A", "2"), ("Z", "9")]));
        assert_eq!(out, "# mine\nA=2\nB='x \"y\"'\nnot a line\n1C=no\nZ=9\n");
    }

    #[test]
    fn the_file_is_ignored_by_git_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".gitignore"), "target/").unwrap();
        for _ in 0..2 {
            write(dir.path(), Path::new(FILE), &map(&[("A", "1")])).unwrap();
        }
        let ignore = std::fs::read_to_string(dir.path().join(".gitignore")).unwrap();
        assert_eq!(ignore, "target/\n.env.local\n");
        assert_eq!(
            std::fs::read_to_string(dir.path().join(FILE)).unwrap(),
            "A=1\n"
        );
    }
}
