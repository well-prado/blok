//! `blokctl new node` and `blokctl new workflow` scaffolding commands.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::{BlokError, EnabledRuntimeConfig, normalize_runtime_id};
use blok_registry::validate_path_segment;
use serde_json::json;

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

    let existing = load_project_units(project_dir).map_or(0, |u| u.contracts.len());
    let version_dir = project_dir.join("nodes").join(format!("v{major}"));
    let dir = if existing >= GROUPING_THRESHOLD {
        version_dir.join(domain).join(stem)
    } else {
        version_dir.join(stem)
    };
    std::fs::create_dir_all(&dir).map_err(|e| cli_io("mkdir node folder", &e))?;

    let contract_path = dir.join(format!("{stem}.contract.json"));
    let handler_path = dir.join(format!("{stem}.{}", rendered.ext));
    let contract_val = json!({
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
        "effects": []
    });
    let contract_json = serde_json::to_string_pretty(&contract_val)
        .map_err(|e| BlokError::unexpected(e.to_string(), "cli.new"))?;

    std::fs::write(&contract_path, format!("{contract_json}\n"))
        .map_err(|e| cli_io("write contract", &e))?;
    std::fs::write(&handler_path, rendered.source).map_err(|e| cli_io("write node handler", &e))?;

    let loaded = load_project_units(project_dir)?;
    let _ = write_dynamic_workflow_schema(project_dir, &loaded.contracts);

    let mut out = format!(
        "Created node \"{node_id}\" ({}):\n  - {}\n  - {}\n",
        rendered.runtime_id,
        contract_path.display(),
        handler_path.display()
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
    Ok(out)
}

/// Records the node's runtime in `blok.json` so boot readiness and `doctor` cover it. Returns
/// whether it was newly added; a project without a readable `blok.json` is left alone.
fn enable_runtime(project_dir: &Path, runtime_id: &str) -> bool {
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
