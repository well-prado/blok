//! `blokctl node publish <family/name@major> --to <catalog>`: copies one of the app's nodes into a
//! catalog folder as a pack of its own (`nodes/<family>/<name>/`), after checking that it can live
//! there alone: a closed contract, its errors and effects declared, a test beside it, no secret
//! read from the environment and no import from outside its folder. The pack's `node.json`, its
//! `CHANGELOG.md` and the catalog's `index.json` and `NODES.md` (what an agent and the Brain read)
//! are written with it.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory};
use blok_registry::BlockFile;
use serde_json::{Map, Value, json};

use crate::commands::catalog::{collect, fail, text};
use crate::commands::node_catalog::NodeId;

/// What `blokctl node publish` takes besides the node id.
#[derive(Debug, Default, Clone)]
pub struct PublishOptions {
    /// The catalog folder (a checkout of the catalog repository, or a new folder).
    pub to: PathBuf,
    /// The version to publish; default: the published one with its patch bumped, else `<major>.0.0`.
    pub version: Option<String>,
    /// Search words for `node search`, besides the id and the description.
    pub keywords: Vec<String>,
    /// The line for `CHANGELOG.md`.
    pub message: Option<String>,
}

/// `blokctl node publish`.
pub fn cmd_node_publish(
    project_dir: &Path,
    id: &str,
    options: &PublishOptions,
) -> Result<String, BlokError> {
    let node = NodeId::parse(id)?;
    let (contract, folder) = app_node(project_dir, &node)?;
    let mut files = Vec::new();
    collect(&folder, &folder, &mut files)?;
    files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    let problems = check(&contract, &files);
    if !problems.is_empty() {
        let msg = format!(
            "{} cannot be published yet:\n  - {}",
            node.id(),
            problems.join("\n  - ")
        );
        return Err(fail("node_not_publishable", msg, ErrorCategory::Validation));
    }
    let pack = options
        .to
        .join(format!("nodes/{}/{}", node.family, node.name));
    let published = read_json(&pack.join("node.json"));
    let version = next_version(&node, published.as_ref(), options.version.as_deref())?;
    if published.is_some() && options.version.is_none() && same_files(&pack, &node, &files) {
        return Ok(format!(
            "{} is already in {} as it is in the app: nothing to publish.\n",
            node.id(),
            options.to.display()
        ));
    }
    write_pack(&pack, &node, &files)?;
    let mut keywords = options.keywords.clone();
    let kept = published
        .as_ref()
        .and_then(|p| p.get("keywords"))
        .and_then(Value::as_array);
    keywords.extend(
        kept.into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned),
    );
    let manifest = manifest(project_dir, &node, &contract, &files, &version, &keywords);
    write_json(&pack.join("node.json"), &manifest)?;
    write_docs(&pack, &node, &contract, &version, options)?;
    let mut entry = manifest;
    if let Some(map) = entry.as_object_mut() {
        map.insert(
            "path".into(),
            json!(format!("nodes/{}/{}", node.family, node.name)),
        );
        map.insert("contract".into(), contract);
    }
    update_index(&options.to, &entry)?;
    Ok(format!(
        "Published {} version {version} to {}: {} file(s) in nodes/{}/{}/, listed in index.json and NODES.md.\n\
         Next: commit it and tag it `{}/{}@{version}`, then push; `blokctl node add {}` adds it to any app.\n",
        node.id(),
        options.to.display(),
        files.len(),
        node.family,
        node.name,
        node.family,
        node.name,
        node.id()
    ))
}

/// The app's contract for `node` and the folder that holds it. The contract is read as plain
/// JSON, not loaded, so that one the loader refuses still gets every reason from `check`.
fn app_node(project_dir: &Path, node: &NodeId) -> Result<(Value, PathBuf), BlokError> {
    let id = node.id();
    let mut files = Vec::new();
    let nodes = project_dir.join("nodes");
    if nodes.is_dir() {
        collect(&nodes, &nodes, &mut files)?;
    }
    let found = files.iter().find_map(|f| {
        let contract: Value = f
            .relative_path
            .ends_with(".contract.json")
            .then(|| serde_json::from_str(&f.content).ok())??;
        (text(&contract, "id") == id).then(|| (contract, f.relative_path.clone()))
    });
    let Some((contract, rel)) = found else {
        let msg =
            format!("The app has no node {id} in nodes/ (`blokctl new node {id}` makes one).");
        return Err(fail("node_not_found", msg, ErrorCategory::NotFound));
    };
    let path = nodes.join(rel);
    let folder = path
        .parent()
        .map_or_else(|| nodes.clone(), Path::to_path_buf);
    Ok((contract, folder))
}

/// Every reason the node cannot travel alone; empty when it can.
fn check(contract: &Value, files: &[BlockFile]) -> Vec<String> {
    let mut problems = Vec::new();
    if text(contract, "description").trim().is_empty() {
        problems.push("the contract has no \"description\" (search reads it)".to_owned());
    }
    for key in ["errors", "effects"] {
        if !contract.get(key).is_some_and(Value::is_array) {
            problems.push(format!(
                "the contract does not declare \"{key}\" (a list, maybe empty)"
            ));
        }
    }
    match contract.get("output") {
        Some(output) => open_objects(output, "output", &mut problems),
        None => problems.push("the contract has no \"output\" schema".to_owned()),
    }
    let code: Vec<&BlockFile> = files.iter().filter(|f| is_code(&f.relative_path)).collect();
    if !code.iter().any(|f| !is_test(&f.relative_path)) {
        problems.push("there is no handler file beside the contract".to_owned());
    }
    if !files.iter().any(|f| is_test(&f.relative_path)) {
        problems.push(
            "there is no test beside it (<name>.test.json, a *.test.ts or tests/): a catalog node is a tested node"
                .to_owned(),
        );
    }
    for file in code {
        leaks(file, &mut problems);
    }
    problems
}

/// Objects in `schema` that do not set `"additionalProperties": false`.
fn open_objects(schema: &Value, at: &str, problems: &mut Vec<String>) {
    let Some(map) = schema.as_object() else {
        return;
    };
    let is_object =
        map.get("type").and_then(Value::as_str) == Some("object") || map.contains_key("properties");
    if is_object && map.get("additionalProperties") != Some(&Value::Bool(false)) {
        problems.push(format!(
            "{at} is an open object: set \"additionalProperties\": false"
        ));
    }
    if let Some(props) = map.get("properties").and_then(Value::as_object) {
        for (name, sub) in props {
            open_objects(sub, &format!("{at}.{name}"), problems);
        }
    }
    if let Some(items) = map.get("items") {
        open_objects(items, &format!("{at}[]"), problems);
    }
}

fn is_code(path: &str) -> bool {
    let code = [
        ".ts", ".mts", ".mjs", ".js", ".py", ".rb", ".php", ".ex", ".go", ".rs", ".swift", ".java",
        ".kt", ".cs", ".dart",
    ];
    code.iter().any(|ext| path.ends_with(ext))
}

fn is_test(path: &str) -> bool {
    path.starts_with("tests/")
        || path.ends_with(".test.json")
        || path.contains(".test.")
        || path.ends_with("_test.py")
        || path.ends_with("_test.go")
}

/// Secrets from the environment and imports from outside the node's folder.
fn leaks(file: &BlockFile, problems: &mut Vec<String>) {
    let env = [
        "process.env",
        "os.environ",
        "os.getenv",
        "Deno.env",
        "Bun.env",
        "System.getenv",
        "ENV[",
    ];
    if let Some(found) = env.iter().find(|e| file.content.contains(**e)) {
        problems.push(format!(
            "{} reads {found}: take secrets from ctx.connections",
            file.relative_path
        ));
    }
    let outside = [
        "\"../",
        "'../",
        "from ..",
        "\"../../",
        "require_relative '../",
    ];
    if outside.iter().any(|o| file.content.contains(o)) {
        problems.push(format!(
            "{} imports from outside its folder: copy what it needs into the node's folder",
            file.relative_path
        ));
    }
}

/// The version to publish, refusing one that is not newer or not of the id's major.
fn next_version(
    node: &NodeId,
    published: Option<&Value>,
    asked: Option<&str>,
) -> Result<String, BlokError> {
    let old = published.map(|p| text(p, "version").to_owned());
    let version = match (asked, old.as_deref().and_then(semver)) {
        (Some(v), _) => v.to_owned(),
        (None, Some((a, b, c))) => format!("{a}.{b}.{}", c + 1),
        (None, None) => format!("{}.0.0", node.major),
    };
    let bad = |why: String| fail("node_version_invalid", why, ErrorCategory::Validation);
    let Some(new) = semver(&version) else {
        return Err(bad(format!("\"{version}\" is not a version like 1.2.0.")));
    };
    if new.0 != u64::from(node.major) {
        return Err(bad(format!(
            "{} is major {}: publish {}.x.y, or a new id ({}/{}@{}) for a breaking change.",
            node.id(),
            node.major,
            node.major,
            node.family,
            node.name,
            new.0
        )));
    }
    if let Some(old) = old.as_deref().and_then(semver).filter(|o| *o >= new) {
        return Err(bad(format!(
            "{} is already published at {}.{}.{}: publish a newer version.",
            node.id(),
            old.0,
            old.1,
            old.2
        )));
    }
    Ok(version)
}

fn semver(v: &str) -> Option<(u64, u64, u64)> {
    let mut parts = v.split('.').map(|p| p.parse::<u64>().ok());
    let triple = (parts.next()??, parts.next()??, parts.next()??);
    parts.next().is_none().then_some(triple)
}

fn same_files(pack: &Path, node: &NodeId, files: &[BlockFile]) -> bool {
    let folder = pack.join(node.folder());
    let mut old = Vec::new();
    if collect(&folder, &folder, &mut old).is_err() {
        return false;
    }
    old.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    old.len() == files.len()
        && old
            .iter()
            .zip(files)
            .all(|(a, b)| a.relative_path == b.relative_path && a.content == b.content)
}

/// The node's files into `<pack>/nodes/v<major>/<family>/<name>/`, replacing what was there.
fn write_pack(pack: &Path, node: &NodeId, files: &[BlockFile]) -> Result<(), BlokError> {
    let folder = pack.join(node.folder());
    if folder.is_dir() {
        std::fs::remove_dir_all(&folder).map_err(|e| io("clear", &folder, &e))?;
    }
    for file in files {
        let dest = folder.join(&file.relative_path);
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| io("create", parent, &e))?;
        }
        std::fs::write(&dest, &file.content).map_err(|e| io("write", &dest, &e))?;
    }
    Ok(())
}

/// `node.json`: what `index.json` lists for the node.
fn manifest(
    project_dir: &Path,
    node: &NodeId,
    contract: &Value,
    files: &[BlockFile],
    version: &str,
    keywords: &[String],
) -> Value {
    let mut keywords: Vec<String> = keywords.iter().map(|k| k.to_lowercase()).collect();
    keywords.extend([node.family.clone(), node.name.replace(['-', '_'], " ")]);
    keywords.sort();
    keywords.dedup();
    let list = |key: &str| contract.get(key).cloned().unwrap_or_else(|| json!([]));
    let connections = connections(contract);
    json!({
        "id": node.id(),
        "name": format!("{}/{}", node.family, node.name),
        "version": version,
        "description": text(contract, "description"),
        "keywords": keywords,
        "effects": list("effects"),
        "errors": list("errors"),
        "connections": connections,
        "dependencies": dependencies(project_dir, files),
        "files": files.iter().map(|f| f.relative_path.clone()).collect::<Vec<_>>(),
    })
}

/// The contract's connections as the catalog lists them: provider and fields.
fn connections(contract: &Value) -> Value {
    let mut out = Map::new();
    let declared = contract.get("connections").and_then(Value::as_object);
    for (handle, conn) in declared.into_iter().flatten() {
        let provider = conn
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or(handle);
        let fields = conn.get("fields").cloned().unwrap_or_else(|| json!({}));
        out.insert(
            handle.clone(),
            json!({ "provider": provider, "fields": fields }),
        );
    }
    Value::Object(out)
}

/// The packages the node's code imports, at the versions the app's `package.json` pins.
fn dependencies(project_dir: &Path, files: &[BlockFile]) -> Value {
    let package = read_json(&project_dir.join("package.json")).unwrap_or_default();
    let pinned = |name: &str| {
        ["dependencies", "devDependencies"]
            .iter()
            .find_map(|k| package.get(*k).and_then(|d| d.get(name)).cloned())
            .unwrap_or_else(|| json!("*"))
    };
    let mut out = Map::new();
    for file in files.iter().filter(|f| !is_test(&f.relative_path)) {
        for spec in imports(&file.content) {
            let mut parts = spec.split('/');
            let first = parts.next().unwrap_or("");
            let name = if first.starts_with('@') {
                format!("{first}/{}", parts.next().unwrap_or(""))
            } else {
                first.to_owned()
            };
            out.insert(name.clone(), pinned(&name));
        }
    }
    Value::Object(out)
}

/// Bare package names in `from "x"` and `import("x")`/`require("x")`.
fn imports(code: &str) -> Vec<&str> {
    let mut found = Vec::new();
    for marker in [
        "from \"",
        "from '",
        "import(\"",
        "import('",
        "require(\"",
        "require('",
    ] {
        for (at, _) in code.match_indices(marker) {
            let rest = &code[at + marker.len()..];
            let end = rest.find(['"', '\'']).unwrap_or(0);
            let spec = &rest[..end];
            let builtin = ["node:", "bun:", "."];
            if !spec.is_empty() && spec != "bun" && !builtin.iter().any(|b| spec.starts_with(b)) {
                found.push(spec);
            }
        }
    }
    found
}

/// The pack's `README.md` (kept when the pack has its own) and `CHANGELOG.md` (newest first).
fn write_docs(
    pack: &Path,
    node: &NodeId,
    contract: &Value,
    version: &str,
    options: &PublishOptions,
) -> Result<(), BlokError> {
    let readme = pack.join("README.md");
    if !readme.exists() {
        write_text(&readme, &node_doc(&node.id(), contract, "#"))?;
    }
    let changelog = pack.join("CHANGELOG.md");
    let old = std::fs::read_to_string(&changelog).unwrap_or_default();
    let old = old
        .strip_prefix("# Changelog\n")
        .unwrap_or(&old)
        .trim_start();
    let line = options
        .message
        .clone()
        .unwrap_or_else(|| "Published with `blokctl node publish`.".to_owned());
    let text = format!(
        "# Changelog\n\n## {version} ({})\n\n- {line}\n\n{old}",
        today()
    );
    write_text(&changelog, text.trim_end())
}

/// One node as Markdown: what it does, its input and output, errors, effects, connections and
/// how to add it. `heading` is `#` for a README, `##` for a section of `NODES.md`.
pub(crate) fn node_doc(id: &str, contract: &Value, heading: &str) -> String {
    let mut out = format!("{heading} {id}\n\n{}\n\n", text(contract, "description"));
    for (title, key) in [("Input", "input"), ("Output", "output")] {
        let props = contract.get(key).and_then(|s| s.get("properties"));
        let required: Vec<&str> = contract
            .get(key)
            .and_then(|s| s.get("required"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        let fields: Vec<String> = props
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(name, s)| {
                let kind = s
                    .get("type")
                    .map_or_else(|| "any".to_owned(), ToString::to_string);
                let star = if required.contains(&name.as_str()) {
                    " (required)"
                } else {
                    ""
                };
                format!("`{name}` {}{star}", kind.trim_matches('"'))
            })
            .collect();
        let _ = writeln!(out, "- {title}: {}", none_if_empty(&fields));
    }
    for (title, key) in [("Errors", "errors"), ("Effects", "effects")] {
        let items: Vec<String> = contract
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(|v| format!("`{}`", v.as_str().unwrap_or("")))
            .collect();
        let _ = writeln!(out, "- {title}: {}", none_if_empty(&items));
    }
    let conns: Vec<String> = contract
        .get("connections")
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .map(|(h, _)| format!("`{h}`"))
        .collect();
    let _ = writeln!(out, "- Connections: {}", none_if_empty(&conns));
    let _ = writeln!(out, "- Add: `blokctl node add {id}`");
    out
}

fn none_if_empty(items: &[String]) -> String {
    if items.is_empty() {
        "none".to_owned()
    } else {
        items.join(", ")
    }
}

/// `index.json` with the node listed (replacing an older entry), then `NODES.md` from it.
fn update_index(catalog: &Path, entry: &Value) -> Result<(), BlokError> {
    let path = catalog.join("index.json");
    let mut index = read_json(&path).unwrap_or_else(|| json!({}));
    let Some(map) = index.as_object_mut() else {
        let msg = format!("{} is not a JSON object.", path.display());
        return Err(fail(
            "catalog_unreadable",
            msg,
            ErrorCategory::Configuration,
        ));
    };
    let nodes = map.entry("nodes").or_insert_with(|| json!([]));
    let mut list: Vec<Value> = nodes.as_array().cloned().unwrap_or_default();
    list.retain(|n| text(n, "id") != text(entry, "id"));
    list.push(entry.clone());
    list.sort_by(|a, b| text(a, "id").cmp(text(b, "id")));
    *nodes = Value::Array(list);
    write_json(&path, &index)?;
    write_text(&catalog.join("NODES.md"), &nodes_md(&index))
}

/// `NODES.md`: every node the catalog offers, one section each, for agents and the Brain.
pub(crate) fn nodes_md(index: &Value) -> String {
    let mut out = String::from(
        "# BLOK node catalog\n\nEvery node this catalog offers, one section each. Before writing a node, find one here or with \
         `blokctl node search <words>`, then `blokctl node add <id>`. Generated by `blokctl node publish` and \
         `bun run index`: never edit by hand.\n\n",
    );
    let list = |key: &str| {
        index
            .get(key)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
    };
    for entry in list("nodes") {
        let contract = entry.get("contract").cloned().unwrap_or_default();
        out.push_str(&node_doc(text(&entry, "id"), &contract, "##"));
        let _ = writeln!(
            out,
            "- Version: {} (published alone)\n",
            text(&entry, "version")
        );
    }
    for connector in list("connectors") {
        let contracts = connector
            .get("nodes")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        for contract in contracts {
            out.push_str(&node_doc(text(&contract, "id"), &contract, "##"));
            let _ = writeln!(
                out,
                "- Version: {} (connector {})\n",
                text(&connector, "version"),
                text(&connector, "name")
            );
        }
    }
    out.trim_end().to_owned() + "\n"
}

fn read_json(path: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&raw).ok()
}

fn write_json(path: &Path, value: &Value) -> Result<(), BlokError> {
    let text = serde_json::to_string_pretty(value)
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.catalog"))?;
    write_text(path, &text)
}

fn write_text(path: &Path, text: &str) -> Result<(), BlokError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io("create", parent, &e))?;
    }
    let body = if text.ends_with('\n') {
        text.to_owned()
    } else {
        format!("{text}\n")
    };
    std::fs::write(path, body).map_err(|e| io("write", path, &e))
}

fn io(what: &str, path: &Path, e: &std::io::Error) -> BlokError {
    let msg = format!("Could not {what} {}: {e}", path.display());
    fail("catalog_unwritable", msg, ErrorCategory::Internal)
}

/// Today in UTC as `YYYY-MM-DD` (civil from days, Howard Hinnant's algorithm).
fn today() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let days = i64::try_from(secs / 86_400).unwrap_or(0) + 719_468;
    let era = days.div_euclid(146_097);
    let doe = days - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, content: &str) -> BlockFile {
        BlockFile {
            relative_path: path.to_owned(),
            content: content.to_owned(),
        }
    }

    fn closed() -> Value {
        json!({ "description": "Slugs.", "errors": [], "effects": [],
            "output": { "type": "object", "additionalProperties": false,
                "properties": { "slug": { "type": "string" } } } })
    }

    #[test]
    fn a_closed_tested_self_contained_node_passes() {
        let files = [
            file(
                "slugify.ts",
                "export default async function execute(i) { return i; }",
            ),
            file("slugify.test.json", "[]"),
        ];
        assert_eq!(check(&closed(), &files), Vec::<String>::new());
    }

    #[test]
    fn each_rule_names_what_breaks_it() {
        let mut open = closed();
        open["output"]["additionalProperties"] = json!(true);
        let files = [file(
            "x.ts",
            "import a from \"../../lib/db\"; process.env.KEY",
        )];
        let problems = check(&open, &files).join("\n");
        for needle in [
            "open object",
            "no test",
            "process.env",
            "outside its folder",
        ] {
            assert!(problems.contains(needle), "{needle}: {problems}");
        }
    }

    #[test]
    fn versions_move_forward_inside_the_major() {
        let node = NodeId::parse("text/slugify@1").ok();
        let node = node.as_ref();
        let Some(node) = node else { return };
        let old = json!({ "version": "1.2.3" });
        assert_eq!(
            next_version(node, None, None).ok().as_deref(),
            Some("1.0.0")
        );
        assert_eq!(
            next_version(node, Some(&old), None).ok().as_deref(),
            Some("1.2.4")
        );
        assert!(next_version(node, Some(&old), Some("1.2.3")).is_err());
        assert!(next_version(node, Some(&old), Some("2.0.0")).is_err());
    }

    #[test]
    fn imports_name_packages_not_relative_files() {
        let code = "import x from \"slugify\"; import y from '@scope/pkg/sub'; import z from \"./a\"; import fs from \"node:fs\";";
        assert_eq!(imports(code), vec!["slugify", "@scope/pkg/sub"]);
    }
}
