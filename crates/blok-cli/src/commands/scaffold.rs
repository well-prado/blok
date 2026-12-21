//! `blokctl new node` and `blokctl new workflow` scaffolding commands.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::{BlokError, EnabledRuntimeConfig, ErrorCategory, normalize_runtime_id};
use blok_registry::validate_path_segment;
use serde_json::json;

use crate::commands::node_test::starter_test;
use crate::commands::scaffold_templates::render_node_template;
use crate::project::{
    BlokProjectConfig, cli_io, load_project_units, sanitize_slug, write_dynamic_workflow_schema,
};

const GROUPING_THRESHOLD: usize = 20;

/// `blokctl new node <domain/name@1> [--runtime nodejs|bun|python3|go|rust|java|kotlin|csharp|php|ruby|elixir|swift|dart]`
///
/// Follows the canonical Blok 3 layout:
/// - `<= 20` nodes: `nodes/v<major>/<name>/<name>.{contract.json,<ext>}`
/// - `> 20` nodes:  `nodes/v<major>/<group>/<name>/<name>.{contract.json,<ext>}`
pub fn cmd_new_node(project_dir: &Path, node_id: &str, runtime: &str) -> Result<String, BlokError> {
    let (domain, stem, major) = parse_node_id_parts(node_id)?;
    let (canonical_rt, _) = normalize_runtime_id(runtime);
    let rendered = render_node_template(&canonical_rt, node_id, stem);

    let dir = node_dir(project_dir, node_id, domain, stem, major)?;
    std::fs::create_dir_all(&dir).map_err(|e| cli_io("mkdir node folder", &e))?;

    let contract_path = dir.join(format!("{stem}.contract.json"));
    let handler_path = dir.join(format!("{stem}.{}", rendered.ext));
    let contract_val = json!({
        "$schema": blok_domain::schemas::schema_id_v1("contract"),
        "id": node_id,
        "description": format!("Custom node {node_id}."),
        "input": { "type": "object", "properties": {} },
        "output": {
            "type": "object",
            "properties": {
                "ok": { "type": "boolean" },
                "echo": {}
            },
            "required": ["ok"],
            "additionalProperties": false
        },
        "errors": [],
        "effects": [],
        "reuse": { "checked": [], "why": "" }
    });
    let contract_json = serde_json::to_string_pretty(&contract_val)
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.new"))?;

    std::fs::write(&contract_path, format!("{contract_json}\n"))
        .map_err(|e| cli_io("write contract", &e))?;
    std::fs::write(&handler_path, rendered.source).map_err(|e| cli_io("write node handler", &e))?;
    let test_path = dir.join(format!("{stem}.test.json"));
    std::fs::write(&test_path, starter_test(node_id)).map_err(|e| cli_io("write node test", &e))?;

    let loaded = load_project_units(project_dir)?;
    let _ = write_dynamic_workflow_schema(project_dir, &loaded.contracts);
    let _ = crate::node_types::write_polyglot_types(project_dir, &loaded);

    let mut out = format!(
        "Created node \"{node_id}\" ({}):\n  - {}\n  - {}\n  - {} (run it: blokctl test {node_id})\n",
        rendered.runtime_id,
        contract_path.display(),
        handler_path.display(),
        test_path.display()
    );
    if enable_runtime(project_dir, rendered.runtime_id) {
        let _ = writeln!(
            out,
            "Enabled {} in blok.json (`blokctl doctor` now checks its toolchain).",
            rendered.runtime_id
        );
    }
    let _ = writeln!(
        out,
        "Runs on the persistent {} worker (needs `{}` on PATH, or set BLOK_{}_BIN).",
        rendered.runtime_id,
        rendered.toolchain,
        rendered.toolchain.to_ascii_uppercase()
    );
    if rendered.compiled {
        let _ = writeln!(
            out,
            "Compiled into .blok/build/ on first use (warmed when `blokctl dev`/`serve` boots); rebuilt only when a handler changes."
        );
    }
    out.push_str(REUSE_NOTE);
    Ok(out)
}

/// Printed after `new node`: the node is not done until its contract answers "does this exist?".
const REUSE_NOTE: &str = "Reuse first: before writing this handler, check the built-in nodes (db/query@1, db/write@1, http/request@1, queue/enqueue@1, render/template@1, data/map@1, ...), `blokctl blocks list` and `blokctl node search <words>`. Then fill the contract's \"reuse\": { \"checked\": [..], \"why\": \"..\" }, or delete this node; `blokctl doctor --reuse` fails until it says why.\n";

/// The folder for a new node: flat (`nodes/v1/<name>/`) while the project is small, grouped by
/// domain (`nodes/v1/<domain>/<name>/`) past [`GROUPING_THRESHOLD`] or when another domain's node
/// already owns the flat folder. Never an existing node's folder: scaffolding must not overwrite.
fn node_dir(
    project_dir: &Path,
    node_id: &str,
    domain: &str,
    stem: &str,
    major: &str,
) -> Result<PathBuf, BlokError> {
    let loaded = load_project_units(project_dir).unwrap_or_default();
    let version_dir = project_dir.join("nodes").join(format!("v{major}"));
    let contract = format!("{stem}.contract.json");
    let flat = version_dir.join(stem);
    let dir = if loaded.contracts.len() >= GROUPING_THRESHOLD || flat.join(&contract).exists() {
        version_dir.join(domain).join(stem)
    } else {
        flat
    };
    let taken = loaded
        .contract_paths
        .get(node_id)
        .cloned()
        .or_else(|| Some(dir.join(&contract)).filter(|path| path.exists()));
    if let Some(path) = taken {
        return Err(BlokError::new(
            "node_already_exists",
            format!(
                "Cannot create {node_id}: {} already holds a node.",
                path.display()
            ),
            "cli.new",
            ErrorCategory::Conflict,
        )
        .with_remediation("Pick another node name or edit the existing node."));
    }
    Ok(dir)
}

/// Records the node's runtime in `blok.json` so boot readiness and `doctor` cover it. Returns
/// whether it was newly added; a project without a readable `blok.json` is left alone.
pub(crate) fn enable_runtime(project_dir: &Path, runtime_id: &str) -> bool {
    let Ok(mut project) = BlokProjectConfig::load(project_dir) else {
        return false;
    };
    if project.runtimes.enabled.contains_key(runtime_id) {
        return false;
    }
    project
        .runtimes
        .enabled
        .insert(runtime_id.to_owned(), EnabledRuntimeConfig::default());
    project.save(project_dir).is_ok()
}

/// `blokctl new workflow <name|group/name> [--method POST] [--path /<name>] [--node <id>]`
///
/// Mirrors the canonical node folder layout (`workflows/v1/<name>/<name>.json` or
/// `workflows/v1/<group>/<name>/<name>.json`) with exact relative `$schema` paths.
pub fn cmd_new_workflow(
    project_dir: &Path,
    name: &str,
    method: &str,
    route_path: Option<&str>,
    node_id: &str,
) -> Result<String, BlokError> {
    let (group, slug) = parse_workflow_name(name)?;
    let http_method = method.to_uppercase();
    let path = route_path.map_or_else(
        || match &group {
            Some(g) => format!("/{g}/{slug}"),
            None => format!("/{slug}"),
        },
        ToOwned::to_owned,
    );
    let (wf_dir, schema_rel) = match &group {
        Some(g) => (
            project_dir.join("workflows/v1").join(g).join(&slug),
            "../../../../.blok/project-workflow.schema.json",
        ),
        None => (
            project_dir.join("workflows/v1").join(&slug),
            "../../../.blok/project-workflow.schema.json",
        ),
    };
    std::fs::create_dir_all(&wf_dir).map_err(|e| cli_io("mkdir workflows", &e))?;
    let wf_path = wf_dir.join(format!("{slug}.json"));

    let wf_val = json!({
        "$schema": schema_rel,
        "name": name,
        "description": format!("Workflow {name}."),
        "version": "1.0.0",
        "trigger": {
            "http": {
                "method": http_method,
                "path": path,
                "status": 200
            }
        },
        "steps": [{
            "name": "main",
            "node": node_id,
            "inputs": {}
        }]
    });
    let wf_json = serde_json::to_string_pretty(&wf_val)
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.new"))?;
    std::fs::write(&wf_path, format!("{wf_json}\n")).map_err(|e| cli_io("write workflow", &e))?;
    Ok(format!(
        "Created workflow \"{name}\" ({http_method} {path}) at {}.\n",
        wf_path.display()
    ))
}

fn parse_workflow_name(raw: &str) -> Result<(Option<String>, String), BlokError> {
    if let Some((raw_group, raw_name)) = raw.split_once('/') {
        let g = sanitize_slug(raw_group);
        let n = sanitize_slug(raw_name);
        if g.is_empty() || n.is_empty() {
            return Err(BlokError::invalid_input(
                "Workflow `<group>/<name>` segments must be non-empty alphanumeric slugs.",
                "cli.new",
            ));
        }
        return Ok((Some(g), n));
    }
    let slug = sanitize_slug(raw);
    if slug.is_empty() {
        return Err(BlokError::invalid_input(
            "Workflow name must contain at least one alphanumeric character.",
            "cli.new",
        ));
    }
    Ok((None, slug))
}

fn parse_node_id_parts(node_id: &str) -> Result<(&str, &str, &str), BlokError> {
    let (without_ver, ver) = match node_id.split_once('@') {
        Some((lhs, rhs)) if !rhs.is_empty() && rhs.bytes().all(|b| b.is_ascii_digit()) => {
            (lhs, rhs)
        }
        _ => (node_id, "1"),
    };
    let Some((domain, name)) = without_ver.split_once('/') else {
        return Err(BlokError::invalid_input(
            format!("Invalid node id \"{node_id}\": expected `<domain>/<name>@1`."),
            "cli.new",
        ));
    };
    validate_path_segment(domain, "cli.new")?;
    validate_path_segment(name, "cli.new")?;
    Ok((domain, name, ver))
}
