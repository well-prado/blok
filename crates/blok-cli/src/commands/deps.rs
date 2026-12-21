//! `blokctl deps add|lock|ls` (ADR 0042): third-party packages of the polyglot handlers.
//!
//! A node lists its packages in its contract's `uses.packages`; `deps lock` resolves each
//! language's packages with the language's own tool and commits the lock under `locks/<slug>/`;
//! every build installs from that lock alone. `blokctl check` fails while contracts and locks
//! differ, and `blokctl dev` relocks by itself.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use blok_domain::{BlokError, ErrorCategory};
use blok_triggers::polyglot::deps::{self, LockState, Wanted};
use blok_triggers::{PolyHandler, PolyLang};

use crate::commands::engine_loader::discover_polyglot_handlers;
use crate::project::{BlokProjectConfig, cli_io};

const NODE: &str = "cli.deps";

/// The packages of one `locks/<slug>/` folder (Java and Kotlin share one).
struct Group {
    lang: PolyLang,
    handlers: Vec<PolyHandler>,
    wanted: Vec<Wanted>,
}

fn invalid(message: impl Into<String>) -> BlokError {
    BlokError::new("invalid_packages", message, NODE, ErrorCategory::Validation)
}

/// Every polyglot handler of the project and the packages wanted per lock folder, for the
/// languages that support packages.
fn groups(project_dir: &Path) -> Result<BTreeMap<&'static str, Group>, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    let handlers = discover_polyglot_handlers(project_dir, &project)?;
    let wanted = deps::uses_of(&handlers)
        .and_then(|uses| deps::wanted(&handlers, &uses))
        .map_err(invalid)?;
    let mut out: BTreeMap<&'static str, Group> = BTreeMap::new();
    for lang in PolyLang::ALL
        .into_iter()
        .filter(|l| deps::backend(*l).is_some())
    {
        let group = out.entry(deps::locks_slug(lang)).or_insert_with(|| Group {
            lang,
            handlers: Vec::new(),
            wanted: Vec::new(),
        });
        group
            .handlers
            .extend(handlers.iter().filter(|h| h.lang == lang).cloned());
        for w in wanted.get(&lang).into_iter().flatten() {
            if !group.wanted.iter().any(|seen| seen.name == w.name) {
                group.wanted.push(w.clone());
            }
        }
    }
    for group in out.values_mut() {
        group.wanted.sort_by(|a, b| a.name.cmp(&b.name));
    }
    Ok(out)
}

/// What `blokctl check` reports about packages: names and versions a language refuses, and locks
/// that differ from the contracts.
pub(crate) fn check_problems(project_dir: &Path) -> Vec<String> {
    let groups = match groups(project_dir) {
        Ok(groups) => groups,
        Err(err) => return vec![format!("packages: {}", err.message)],
    };
    let mut problems = Vec::new();
    for (slug, group) in groups {
        let Some(backend) = deps::backend(group.lang) else {
            continue;
        };
        let found = deps::problems(backend, &group.wanted);
        if !found.is_empty() {
            problems.extend(found);
            continue;
        }
        let locks = project_dir.join("locks").join(slug);
        let state = deps::lock_state(project_dir, group.lang, &group.wanted);
        if group.wanted.is_empty() {
            if locks.exists() {
                problems.push(format!(
                    "locks/{slug}/ holds packages no contract declares any more: run `blokctl deps lock`"
                ));
            }
        } else if state != LockState::Fresh {
            problems.push(format!(
                "the {slug} packages in uses.packages differ from locks/{slug}/: run `blokctl deps lock` and commit locks/"
            ));
        }
    }
    problems
}

/// `blokctl deps lock [--lang <slug>,...]`: resolves and writes `locks/<slug>/` for every language
/// with packages (or only `langs`), and removes the locks of a language that has none left.
pub async fn cmd_deps_lock(project_dir: &Path, langs: &[String]) -> Result<String, BlokError> {
    let only = parse_langs(langs)?;
    let mut report = String::new();
    for (slug, group) in groups(project_dir)? {
        if !only.is_empty() && !only.iter().any(|l| deps::locks_slug(*l) == slug) {
            continue;
        }
        let locks = project_dir.join("locks").join(slug);
        if group.wanted.is_empty() {
            if locks.exists() {
                std::fs::remove_dir_all(&locks).map_err(|e| cli_io("remove old locks", &e))?;
                let _ = writeln!(
                    report,
                    "  - locks/{slug}/ removed: no node declares packages"
                );
            }
            continue;
        }
        eprintln!("blok: locking the {slug} packages");
        let refs: Vec<&PolyHandler> = group.handlers.iter().collect();
        deps::lock(project_dir, group.lang, &refs, &group.wanted).await?;
        let _ = writeln!(
            report,
            "  ✓ locks/{slug}/ ({} package(s))",
            group.wanted.len()
        );
    }
    if report.is_empty() {
        return Ok("No node declares packages in uses.packages; nothing to lock.\n".to_owned());
    }
    Ok(format!(
        "Locked:\n{report}Commit locks/ with the contracts.\n"
    ))
}

/// `blokctl deps ls`: every package per language, the nodes that want it and the lock's state.
pub fn cmd_deps_ls(project_dir: &Path) -> Result<String, BlokError> {
    let mut out = String::new();
    for (slug, group) in groups(project_dir)? {
        if group.wanted.is_empty() {
            continue;
        }
        let state = match deps::lock_state(project_dir, group.lang, &group.wanted) {
            LockState::Fresh => "locked",
            LockState::Missing => "not locked: run `blokctl deps lock`",
            LockState::Stale => "lock out of date: run `blokctl deps lock`",
        };
        let _ = writeln!(out, "{slug} (locks/{slug}/, {state})");
        for w in &group.wanted {
            let nodes: Vec<&str> = node_ids_wanting(&group, &w.name);
            let _ = writeln!(out, "  {} {}  ({})", w.name, w.version, nodes.join(", "));
        }
    }
    if out.is_empty() {
        out.push_str("No node declares packages in uses.packages.\n");
    }
    Ok(out)
}

fn node_ids_wanting<'a>(group: &'a Group, name: &str) -> Vec<&'a str> {
    let uses = deps::uses_of(&group.handlers).unwrap_or_default();
    group
        .handlers
        .iter()
        .filter(|h| uses.get(&h.node_id).is_some_and(|p| p.contains_key(name)))
        .map(|h| h.node_id.as_str())
        .collect()
}

/// `blokctl deps add <node id> <package>[@version]`: writes the package into the node's
/// contract (the newest version when none is given) and locks its language.
pub async fn cmd_deps_add(
    project_dir: &Path,
    node_id: &str,
    package: &str,
) -> Result<String, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    let handler = discover_polyglot_handlers(project_dir, &project)?
        .into_iter()
        .find(|h| h.node_id == node_id)
        .ok_or_else(|| {
            invalid(format!(
                "{node_id} is not a node with a Go, Rust, Ruby, PHP, Elixir, Dart, Swift, Java, Kotlin or C# handler. \
                 Node.js, Bun and Python nodes install from package.json / requirements.txt."
            ))
        })?;
    let lang = handler.lang;
    let backend = deps::backend(lang).ok_or_else(|| {
        invalid(format!(
            "Packages are not supported for {} nodes yet (ADR 0042).",
            lang.slug()
        ))
    })?;
    let (name, version) = split_package(package);
    if !backend.accepts_name(name) {
        return Err(invalid(format!(
            "\"{name}\" is not a {} package name.",
            lang.slug()
        )));
    }
    let version = match version {
        Some(v) => v.to_owned(),
        None => {
            let owned = name.to_owned();
            tokio::task::spawn_blocking(move || backend.latest(&owned))
                .await
                .map_err(|e| BlokError::unexpected(e.to_string(), NODE))?
                .map_err(invalid)?
        }
    };
    backend
        .check_version(name, &version)
        .map_err(|why| invalid(format!("{name} \"{version}\": {why}")))?;
    let contract = handler
        .path
        .with_file_name(format!("{}.contract.json", stem(&handler.path)));
    let raw = std::fs::read_to_string(&contract).map_err(|e| cli_io("read the contract", &e))?;
    let edited = set_package(&raw, name, &version).map_err(invalid)?;
    std::fs::write(&contract, edited).map_err(|e| cli_io("write the contract", &e))?;
    let locked = cmd_deps_lock(project_dir, &[lang.slug().to_owned()]).await?;
    Ok(format!(
        "Added {name} \"{version}\" to {node_id} ({}).\n{locked}",
        contract.display()
    ))
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// `name@version` or `name`; an `@` that starts the name or leads into a path is part of it.
fn split_package(raw: &str) -> (&str, Option<&str>) {
    match raw.rsplit_once('@') {
        Some((name, version)) if !name.is_empty() && !version.contains('/') => {
            (name, Some(version))
        }
        _ => (raw, None),
    }
}

fn parse_langs(raw: &[String]) -> Result<Vec<PolyLang>, BlokError> {
    raw.iter()
        .filter(|name| !name.trim().is_empty())
        .map(|name| {
            PolyLang::parse(name)
                .or_else(|| (name.trim() == "jvm").then_some(PolyLang::Java))
                .ok_or_else(|| invalid(format!("Unknown --lang \"{name}\".")))
        })
        .collect()
}

/// The contract text with `uses.packages.<name>` set to `version`, every other byte kept.
fn set_package(raw: &str, name: &str, version: &str) -> Result<String, String> {
    let mut contract: serde_json::Value =
        serde_json::from_str(raw).map_err(|e| format!("the contract is not valid JSON: {e}"))?;
    let object = contract
        .as_object_mut()
        .ok_or("the contract is not a JSON object")?;
    let uses = object
        .entry("uses")
        .or_insert_with(|| serde_json::json!({}));
    let uses_map = uses.as_object_mut().ok_or("\"uses\" is not an object")?;
    let packages = uses_map
        .entry("packages")
        .or_insert_with(|| serde_json::json!({}));
    packages
        .as_object_mut()
        .ok_or("\"uses\".\"packages\" is not an object")?
        .insert(
            name.to_owned(),
            serde_json::Value::String(version.to_owned()),
        );
    let uses = uses.clone();
    let pretty = |indent: &str| {
        serde_json::to_string_pretty(&uses)
            .unwrap_or_default()
            .replace('\n', &format!("\n{indent}"))
    };
    match top_level_value(raw, "uses") {
        Some((start, end)) => {
            let indent = line_indent(raw, start);
            Ok(format!(
                "{}{}{}",
                &raw[..start],
                pretty(&indent),
                &raw[end..]
            ))
        }
        None => {
            let close = raw.rfind('}').ok_or("the contract has no closing brace")?;
            let body_end = raw[..close].trim_end().len();
            let indent = first_key_indent(raw);
            let comma = if raw[..body_end].trim_end().ends_with('{') {
                ""
            } else {
                ","
            };
            Ok(format!(
                "{}{comma}\n{indent}\"uses\": {}\n{}",
                &raw[..body_end],
                pretty(&indent),
                &raw[close..]
            ))
        }
    }
}

/// Leading whitespace of the line holding byte `at`.
fn line_indent(raw: &str, at: usize) -> String {
    let line_start = raw[..at].rfind('\n').map_or(0, |i| i + 1);
    raw[line_start..]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

fn first_key_indent(raw: &str) -> String {
    raw.find('"')
        .map(|at| line_indent(raw, at))
        .filter(|i| !i.is_empty())
        .unwrap_or_else(|| "  ".to_owned())
}

/// Byte span of the value of top-level key `key` in a JSON object text.
fn top_level_value(raw: &str, key: &str) -> Option<(usize, usize)> {
    let bytes = raw.as_bytes();
    let (mut depth, mut i) = (0usize, 0usize);
    while i < bytes.len() {
        match bytes[i] {
            b'{' | b'[' => depth += 1,
            b'}' | b']' => depth = depth.saturating_sub(1),
            b'"' => {
                let end = string_end(bytes, i)?;
                let after = raw[end..].trim_start();
                if depth == 1 && after.starts_with(':') && raw.get(i + 1..end - 1) == Some(key) {
                    let colon = raw.len() - after.len();
                    let value_at =
                        colon + 1 + (raw[colon + 1..].len() - raw[colon + 1..].trim_start().len());
                    let mut stream = serde_json::Deserializer::from_str(&raw[value_at..])
                        .into_iter::<serde_json::Value>();
                    stream.next()?.ok()?;
                    return Some((value_at, value_at + stream.byte_offset()));
                }
                i = end;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// Index just past the closing quote of the string opening at `start`.
fn string_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => return Some(i + 1),
            _ => i += 1,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adding_a_package_keeps_the_rest_of_the_contract() {
        let raw = "{\n  \"id\": \"a/b@1\",\n  \"input\": { \"type\": \"object\" }\n}\n";
        let edited = set_package(raw, "uuid", "1").unwrap();
        assert!(edited.starts_with("{\n  \"id\": \"a/b@1\",\n  \"input\": { \"type\": \"object\" },\n  \"uses\": {\n    \"packages\": {\n      \"uuid\": \"1\"\n    }\n  }\n}"), "{edited}");
        let again = set_package(&edited, "serde", "1").unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&again).unwrap();
        assert_eq!(parsed["uses"]["packages"]["uuid"], "1");
        assert_eq!(parsed["uses"]["packages"]["serde"], "1");
        assert!(
            again.contains("\"input\": { \"type\": \"object\" }"),
            "{again}"
        );
        // A "uses" string inside another value is not the key.
        let tricky = "{\"note\": \"uses\", \"uses\": {\"modules\": [\"x/y@1\"]}}";
        let edited = set_package(tricky, "uuid", "1").unwrap();
        let parsed: serde_json::Value = serde_json::from_str(&edited).unwrap();
        assert_eq!(parsed["note"], "uses");
        assert_eq!(parsed["uses"]["modules"][0], "x/y@1");
    }

    #[test]
    fn package_specs_split_at_the_last_at() {
        assert_eq!(split_package("uuid@1.11"), ("uuid", Some("1.11")));
        assert_eq!(
            split_package("github.com/google/uuid@v1.6.0"),
            ("github.com/google/uuid", Some("v1.6.0"))
        );
        assert_eq!(
            split_package("github.com/google/uuid"),
            ("github.com/google/uuid", None)
        );
    }
}
