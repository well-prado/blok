//! `blokctl new node` and `blokctl new workflow` scaffolding commands.

use std::path::Path;

use blok_domain::{BlokError, RUNTIME_BUN, RUNTIME_NODEJS, RUNTIME_PYTHON3, normalize_runtime_id};

use crate::project::{cli_io, load_project_units, write_dynamic_workflow_schema};

/// `blokctl new node <domain/name@1> [--runtime nodejs|bun|python3]`
pub fn cmd_new_node(project_dir: &Path, node_id: &str, runtime: &str) -> Result<String, BlokError> {
    let (domain, stem) = parse_node_id_parts(node_id)?;
    let (canonical_rt, _) = normalize_runtime_id(runtime);
    let normalized = canonical_rt.trim().to_ascii_lowercase();
    let (resolved_rt, ext, template) = match normalized.as_str() {
        RUNTIME_PYTHON3 | "python3" | "python" | "py" => (
            RUNTIME_PYTHON3,
            "py",
            format!(
                "# Node implementation for {node_id} (Python 3 persistent worker)\ndef execute(input, ctx):\n    return {{\"ok\": True, \"echo\": input}}\n"
            ),
        ),
        RUNTIME_BUN | "bun" => (
            RUNTIME_BUN,
            "ts",
            format!(
                "// Node implementation for {node_id} (Bun TypeScript persistent worker)\nexport default async function execute(input: Record<string, unknown>, _ctx: unknown) {{\n  return {{ ok: true, echo: input }};\n}}\n"
            ),
        ),
        _ => (
            RUNTIME_NODEJS,
            "mjs",
            format!(
                "// Node implementation for {node_id} ({RUNTIME_NODEJS} persistent worker)\nexport default async function execute(input, _ctx) {{\n  return {{ ok: true, echo: input }};\n}}\n"
            ),
        ),
    };

    let dir = project_dir.join("nodes").join(domain);
    std::fs::create_dir_all(&dir).map_err(|e| cli_io("mkdir nodes/<domain>", &e))?;

    let contract_path = dir.join(format!("{stem}.contract.json"));
    let handler_path = dir.join(format!("{stem}.{ext}"));
    let contract_json = format!(
        r#"{{
  "id": "{node_id}",
  "description": "Custom node {node_id}.",
  "input": {{
    "type": "object",
    "properties": {{}}
  }},
  "output": {{
    "type": "object",
    "properties": {{
      "ok": {{ "type": "boolean" }},
      "echo": {{}}
    }},
    "required": ["ok"],
    "additionalProperties": false
  }}
}}
"#
    );

    std::fs::write(&contract_path, contract_json).map_err(|e| cli_io("write contract", &e))?;
    std::fs::write(&handler_path, template).map_err(|e| cli_io("write node handler", &e))?;

    let loaded = load_project_units(project_dir)?;
    let _ = write_dynamic_workflow_schema(project_dir, &loaded.contracts);

    Ok(format!(
        "Created node \"{node_id}\" ({resolved_rt}):\n  - {}\n  - {}\n",
        contract_path.display(),
        handler_path.display()
    ))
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

    let wf_json = format!(
        r#"{{
  "$schema": "../.blok/project-workflow.schema.json",
  "name": "{name}",
  "description": "Workflow {name}.",
  "version": "1.0.0",
  "trigger": {{
    "http": {{
      "method": "{http_method}",
      "path": "{path}",
      "status": 200
    }}
  }},
  "steps": [
    {{
      "name": "main",
      "node": "{node_id}",
      "inputs": {{}}
    }}
  ]
}}
"#
    );
    std::fs::write(&wf_path, wf_json).map_err(|e| cli_io("write workflow", &e))?;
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
    if domain.is_empty() || name.is_empty() {
        return Err(BlokError::invalid_input(
            format!("Invalid node id \"{node_id}\": domain and name must be non-empty."),
            "cli.new",
        ));
    }
    Ok((domain, name))
}

fn sanitize_slug(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect::<String>()
        .trim_matches('-')
        .to_owned()
}
