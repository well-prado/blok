//! `blokctl new node` and `blokctl new workflow` scaffolding commands.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::{BlokError, normalize_runtime_id};
use blok_registry::validate_path_segment;
use serde_json::json;

use crate::commands::scaffold_templates::render_node_template;
use crate::project::{cli_io, load_project_units, sanitize_slug, write_dynamic_workflow_schema};

/// `blokctl new node <domain/name@1> [--runtime nodejs|bun|python3|go|rust|java|kotlin|csharp|php|ruby|elixir|swift|dart]`
pub fn cmd_new_node(project_dir: &Path, node_id: &str, runtime: &str) -> Result<String, BlokError> {
    let (domain, stem) = parse_node_id_parts(node_id)?;
    let (canonical_rt, _) = normalize_runtime_id(runtime);
    let rendered = render_node_template(&canonical_rt, node_id, stem);

    let dir = project_dir.join("nodes").join(domain);
    std::fs::create_dir_all(&dir).map_err(|e| cli_io("mkdir nodes/<domain>", &e))?;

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
        }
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
    if let Some(port) = rendered.sidecar_port {
        let _ = writeln!(
            out,
            "Connect gRPC sidecar: blokctl runtime add {} --endpoint http://127.0.0.1:{port}",
            rendered.runtime_id
        );
    }
    Ok(out)
}

/// `blokctl new workflow <name> [--method POST] [--path /<name>] [--node <id>]`
pub fn cmd_new_workflow(
    project_dir: &Path,
    name: &str,
    method: &str,
    route_path: Option<&str>,
    node_id: &str,
) -> Result<String, BlokError> {
    let slug = sanitize_slug(name);
    if slug.is_empty() {
        return Err(BlokError::invalid_input(
            "Workflow name must contain at least one alphanumeric character.",
            "cli.new",
        ));
    }
    let http_method = method.to_uppercase();
    let path = route_path.map_or_else(|| format!("/{slug}"), ToOwned::to_owned);
    let wf_dir = project_dir.join("workflows");
    std::fs::create_dir_all(&wf_dir).map_err(|e| cli_io("mkdir workflows", &e))?;
    let wf_path = wf_dir.join(format!("{slug}.json"));

    let wf_val = json!({
        "$schema": "../.blok/project-workflow.schema.json",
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

fn parse_node_id_parts(node_id: &str) -> Result<(&str, &str), BlokError> {
    let without_ver = node_id.split('@').next().unwrap_or(node_id);
    let Some((domain, name)) = without_ver.split_once('/') else {
        return Err(BlokError::invalid_input(
            format!("Invalid node id \"{node_id}\": expected `<domain>/<name>@1`."),
            "cli.new",
        ));
    };
    validate_path_segment(domain, "cli.new")?;
    validate_path_segment(name, "cli.new")?;
    Ok((domain, name))
}
