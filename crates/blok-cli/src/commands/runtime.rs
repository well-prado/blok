//! `blokctl init`, `runtime list|add|remove`, and `doctor` commands (modular pluggable runtimes!).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Component, Path};

use blok_domain::{
    BinaryCheckOutcome, BlokError, EnabledRuntimeConfig, ErrorCategory, ProjectRuntimeConfig,
    RUNTIME_NODEJS, RUNTIME_WASI, check_workflows, normalize_runtime_id,
};
use blok_engine::{HostBinaryProbe, RuntimeManager};
use blok_registry::verify_lockfile_integrity;

use crate::agent_docs::write_project_agent_docs;
use crate::commands::scaffold_templates::{greet_starter, greet_starters};
use crate::project::{
    BlokProjectConfig, ProjectDefaultsConfig, ProjectObservabilityConfig, cli_io,
    load_project_units, write_dynamic_workflow_schema,
};

const STARTER_CONTRACT: &str = r#"{
  "id": "demo/greet@1",
  "description": "Greets a caller by name.",
  "input": {
    "type": "object",
    "properties": { "name": { "type": "string" } },
    "required": ["name"]
  },
  "output": {
    "type": "object",
    "properties": { "greeting": { "type": "string" } },
    "required": ["greeting"],
    "additionalProperties": false
  },
  "reuse": {
    "checked": ["data/map@1"],
    "why": "The starter that shows how a handler is written; data/map@1 makes this greeting without a node, so replace or delete it."
  }
}
"#;

/// The starter node's own test, run by `blokctl test`.
const STARTER_TEST: &str = r#"{
  "node": "demo/greet@1",
  "cases": [
    {
      "name": "greets by name",
      "input": { "name": "Blok" },
      "expect": { "output": { "greeting": "Hello, Blok!" } }
    }
  ]
}
"#;

const STARTER_WORKFLOW: &str = r#"{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "hello",
  "description": "Greets the caller by the name in the body.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/hello",
      "status": 200,
      "body": {
        "type": "object",
        "properties": { "name": { "type": "string" } },
        "required": ["name"]
      }
    }
  },
  "steps": [
    {
      "name": "say",
      "node": "demo/greet@1",
      "inputs": { "name": "${request.body.name}" }
    }
  ]
}
"#;

/// `blokctl init <name>` creates `<base_dir>/<name>` and initializes it; `blokctl init` (name `.`)
/// initializes `base_dir` itself, named after the folder.
pub fn cmd_init(
    base_dir: &Path,
    name: &str,
    selected_runtimes: &[String],
    force: bool,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    if name == "." {
        // `--cwd .` has no folder name to read, so it keeps the old default.
        let name = base_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("my-blok-app");
        return init_project(base_dir, name, selected_runtimes, force, probe);
    }
    let mut parts = Path::new(name).components();
    let (Some(Component::Normal(folder)), None) = (parts.next(), parts.next()) else {
        return Err(BlokError::new(
            "invalid_project_name",
            format!("\"{name}\" names the project folder, so it cannot be a path."),
            "cli.init",
            ErrorCategory::Validation,
        )
        .with_remediation(
            "Use a plain name (`blokctl init my-app`); pass `--cwd <parent>` to create it elsewhere.",
        ));
    };
    let folder = folder.to_string_lossy();
    init_project(
        &base_dir.join(&*folder),
        &folder,
        selected_runtimes,
        force,
        probe,
    )
}

/// Initializes a Blok project, probing local runtimes and warning with OS install commands if any selected runtime is missing.
fn init_project(
    project_dir: &Path,
    name: &str,
    selected_runtimes: &[String],
    force: bool,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    if !force && project_dir.join("blok.json").exists() {
        return Err(BlokError::new(
            "project_already_initialized",
            format!("blok.json already exists in {}.", project_dir.display()),
            "cli.init",
            ErrorCategory::Conflict,
        )
        .with_remediation("Pass --force to reinitialize and overwrite blok.json."));
    }
    std::fs::create_dir_all(project_dir.join("nodes/v1/greet"))
        .map_err(|e| cli_io("mkdir nodes/v1/greet", &e))?;
    std::fs::create_dir_all(project_dir.join("workflows/v1/hello"))
        .map_err(|e| cli_io("mkdir workflows/v1/hello", &e))?;

    let mut rt_cfg = ProjectRuntimeConfig::default();
    let mut warnings = Vec::new();
    let starter = select_runtimes(selected_runtimes, &mut rt_cfg, &mut warnings);
    BlokProjectConfig {
        schema: Some(blok_domain::schemas::schema_id_v1("blok")),
        name: name.to_owned(),
        version: "0.1.0".to_owned(),
        blok: Some(env!("CARGO_PKG_VERSION").to_owned()),
        runtimes: rt_cfg.clone(),
        observability: ProjectObservabilityConfig::default(),
        defaults: ProjectDefaultsConfig::default(),
        inertia: crate::project::ProjectInertiaConfig::default(),
        env: Vec::new(),
        retention: None,
        redact: Vec::new(),
        never_store: Vec::new(),
        isolation: None,
        verify: None,
        access: BTreeMap::default(),
        verify_allow: BTreeMap::new(),
        providers: BTreeMap::new(),
        mcp: blok_domain::McpServerConfig::default(),
        standard: None,
        services: BTreeMap::new(),
        budgets: BTreeMap::new(),
        rate_limits: BTreeMap::new(),
        realtime: crate::project::ProjectRealtimeConfig::default(),
        connections: crate::project::ProjectConnectionsConfig::default(),
        edge: None,
    }
    .save(project_dir)?;
    write_starter_files(project_dir, starter, &mut warnings)?;
    let loaded = load_project_units(project_dir)?;
    write_dynamic_workflow_schema(project_dir, &loaded.contracts)?;

    let readiness = RuntimeManager::with_builtin_catalog().check_project_readiness(&rt_cfg, probe);
    let mut out = format!(
        "Initialized Blok project \"{name}\" in {}.\n",
        project_dir.display()
    );
    for w in &warnings {
        let _ = writeln!(&mut out, "Warning: {w}");
    }
    if readiness.ready {
        out.push_str("All selected runtimes are installed and ready on this machine.\n");
    } else {
        let _ = writeln!(
            &mut out,
            "\nACTION REQUIRED:\n{}",
            readiness.format_actionable_error()
        );
    }
    Ok(out)
}

/// Enables the selected runtimes (WASI when none) and picks the starter handler: the first selected
/// runtime, in the user's order, that runs local handlers. When none does (e.g. only WASI), the
/// starter is Node.js and the project declares it, so `doctor` and `deploy` see what it needs.
fn select_runtimes(
    selected: &[String],
    rt_cfg: &mut ProjectRuntimeConfig,
    warnings: &mut Vec<String>,
) -> Option<(&'static str, &'static str, &'static str)> {
    let chosen = if selected.is_empty() {
        vec![RUNTIME_WASI.to_owned()]
    } else {
        selected.to_vec()
    };
    let mut ordered = Vec::with_capacity(chosen.len());
    for raw in &chosen {
        let (canonical, diag) = normalize_runtime_id(raw);
        warnings.extend(diag);
        rt_cfg
            .enabled
            .insert(canonical.clone(), EnabledRuntimeConfig::default());
        ordered.push(canonical);
    }
    greet_starter(ordered.iter().map(String::as_str)).or_else(|| {
        rt_cfg
            .enabled
            .insert(RUNTIME_NODEJS.to_owned(), EnabledRuntimeConfig::default());
        warnings.push(format!(
            "No selected runtime runs local handlers; enabled {RUNTIME_NODEJS} for the starter node."
        ));
        greet_starter([RUNTIME_NODEJS])
    })
}

fn write_starter_files(
    project_dir: &Path,
    starter: Option<(&str, &str, &str)>,
    warnings: &mut Vec<String>,
) -> Result<(), BlokError> {
    let keep = starter.map(|(_, ext, _)| ext);
    warnings.extend(clear_other_starters(project_dir, keep)?);
    std::fs::write(
        project_dir.join("nodes/v1/greet/greet.contract.json"),
        STARTER_CONTRACT,
    )
    .map_err(|e| cli_io("write starter contract", &e))?;
    std::fs::write(
        project_dir.join("nodes/v1/greet/greet.test.json"),
        STARTER_TEST,
    )
    .map_err(|e| cli_io("write starter test", &e))?;
    if let Some((_, ext, source)) = starter {
        std::fs::write(
            project_dir.join(format!("nodes/v1/greet/greet.{ext}")),
            source,
        )
        .map_err(|e| cli_io("write starter handler", &e))?;
    }
    std::fs::write(
        project_dir.join("workflows/v1/hello/hello.json"),
        STARTER_WORKFLOW,
    )
    .map_err(|e| cli_io("write starter workflow", &e))?;
    std::fs::write(
        project_dir.join(".gitignore"),
        ".blok/connections.secret.json\n.blok/packages/\n.blok/build/\n.blok/vm/\n.blok/*.sqlite*\ntarget/\n",
    )
    .map_err(|e| cli_io("write .gitignore", &e))?;
    write_project_agent_docs(project_dir)
}

/// Removes the starter handlers an earlier `init` wrote in another language (`init --force`
/// with other runtimes), so the starter node has one handler. One the developer edited stays,
/// with a warning naming it.
fn clear_other_starters(project_dir: &Path, keep: Option<&str>) -> Result<Vec<String>, BlokError> {
    let mut kept = Vec::new();
    for (_, ext, source) in greet_starters() {
        if Some(*ext) == keep {
            continue;
        }
        let rel = format!("nodes/v1/greet/greet.{ext}");
        let Ok(text) = std::fs::read_to_string(project_dir.join(&rel)) else {
            continue;
        };
        if text == *source {
            std::fs::remove_file(project_dir.join(&rel))
                .map_err(|e| cli_io("remove the old starter handler", &e))?;
        } else {
            kept.push(format!(
                "kept {rel} (edited by you): the starter node now has two handlers, delete the one you do not want."
            ));
        }
    }
    Ok(kept)
}

/// Lists all pluggable runtimes along with live detection status on the user's computer.
pub fn cmd_runtime_list(probe: &dyn HostBinaryProbe) -> String {
    let mgr = RuntimeManager::with_builtin_catalog();
    let reports = mgr.discover_host_runtimes(probe);
    let mut out = format!(
        "Pluggable Blok Runtimes (host OS: {}):\n",
        probe.host_os().as_str()
    );
    for r in reports {
        if r.ready {
            let ver = r
                .requirements
                .first()
                .and_then(|req| match &req.outcome {
                    BinaryCheckOutcome::Installed { version } => version.clone(),
                    _ => None,
                })
                .unwrap_or_else(|| "built-in".to_owned());
            let _ = writeln!(
                &mut out,
                "  [READY]   {:<18} {:<18} ({ver})",
                r.runtime_id, r.display_name
            );
        } else if let Some(req) = r.requirements.first() {
            let status = match &req.outcome {
                BinaryCheckOutcome::Missing => "MISSING".to_owned(),
                BinaryCheckOutcome::VersionTooOld { found, required } => {
                    format!("OLD {found} < {required}")
                }
                BinaryCheckOutcome::Installed { .. } => "READY".to_owned(),
            };
            let _ = writeln!(
                &mut out,
                "  [{status:<7}] {:<18} {:<18} -> install: {}",
                r.runtime_id, r.display_name, req.install_instruction
            );
        }
    }
    out
}

/// Adds a runtime to `blok.json`, failing closed with per-OS install guidance unless `--allow-missing` is set.
pub fn cmd_runtime_add(
    project_dir: &Path,
    runtime_id: &str,
    allow_missing: bool,
    endpoint: Option<&str>,
    port: Option<u16>,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    let mgr = RuntimeManager::with_builtin_catalog();
    let (canonical, warn) = normalize_runtime_id(runtime_id);
    if mgr.spec(&canonical).is_none() {
        return Err(BlokError::invalid_input(
            format!(
                "Unknown runtime \"{canonical}\". Run `blokctl runtime list` to see available pluggable runtimes."
            ),
            "cli.runtime",
        ));
    }

    let check_cfg = ProjectRuntimeConfig::default().with_default_runtime(&canonical);
    let readiness = mgr.check_project_readiness(&check_cfg, probe);
    if !readiness.ready && !allow_missing {
        return Err(BlokError::new(
            "missing_host_runtime",
            format!(
                "Cannot activate \"{canonical}\" yet because it is not ready on this computer:\n{}\n\nInstall it first, or pass --allow-missing to record it in blok.json anyway.",
                readiness.format_actionable_error()
            ),
            "cli.runtime",
            blok_domain::ErrorCategory::Configuration,
        ));
    }

    let mut project = BlokProjectConfig::load(project_dir)?;
    project.runtimes.enabled.insert(
        canonical.clone(),
        EnabledRuntimeConfig {
            endpoint: endpoint.map(ToOwned::to_owned),
            port,
            ..EnabledRuntimeConfig::default()
        },
    );
    project.save(project_dir)?;

    let mut msg = format!("Enabled runtime \"{canonical}\" in blok.json.\n");
    if let Some(w) = warn {
        let _ = writeln!(&mut msg, "Note: {w}");
    }
    if !readiness.ready {
        let _ = writeln!(
            &mut msg,
            "Warning:\n{}",
            readiness.format_actionable_error()
        );
    }
    Ok(msg)
}

/// Removes a runtime from `blok.json`.
pub fn cmd_runtime_remove(project_dir: &Path, runtime_id: &str) -> Result<String, BlokError> {
    let (canonical, _) = normalize_runtime_id(runtime_id);
    let mut project = BlokProjectConfig::load(project_dir)?;
    let removed = project.runtimes.enabled.remove(&canonical).is_some()
        || project.runtimes.enabled.remove(runtime_id).is_some();
    project.save(project_dir)?;
    if removed {
        Ok(format!("Removed runtime \"{canonical}\" from blok.json.\n"))
    } else {
        Ok(format!(
            "Runtime \"{canonical}\" was not enabled in blok.json.\n"
        ))
    }
}

/// Runs full project diagnostics: host runtimes, `blok.lock` SRI integrity, and static workflow contracts.
pub fn cmd_doctor(project_dir: &Path, probe: &dyn HostBinaryProbe) -> Result<String, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    let mgr = RuntimeManager::with_builtin_catalog();
    let readiness = mgr.check_project_readiness(&project.runtimes, probe);
    let lock_problems = verify_lockfile_integrity(project_dir)?;
    let loaded = load_project_units(project_dir)?;
    // System nodes (`run/signal@1`) come with every engine that has a journal.
    let mut contracts = loaded.contracts.clone();
    for contract in blok_engine::system_contracts() {
        contracts.entry(contract.id.clone()).or_insert(contract);
    }
    let (wf_problems, _) = check_workflows(&loaded.workflows, &contracts);

    let mut failures = Vec::new();
    if !readiness.ready {
        failures.push(readiness.format_actionable_error());
    }
    failures.extend(lock_problems);
    failures.extend(wf_problems);

    if !failures.is_empty() {
        return Err(BlokError::new(
            "doctor_failed",
            failures.join("\n"),
            "cli.doctor",
            blok_domain::ErrorCategory::Configuration,
        ));
    }

    let mut warnings =
        crate::commands::engine_loader::stray_connection_env(project_dir, std::env::vars())
            .join("\n");
    if !warnings.is_empty() {
        warnings.push('\n');
    }
    Ok(format!(
        "Doctor OK: {} runtime(s) ready, {} contract(s), {} workflow(s), lockfile verified.\n{}{}",
        readiness.runtimes.len(),
        loaded.contracts.len(),
        loaded.workflows.len(),
        warnings,
        version_note(&project)
    ))
}

/// When blok.json names another BLOK release than this `blokctl`, what to run.
fn version_note(project: &BlokProjectConfig) -> String {
    use crate::commands::release_notes::{CURRENT, Version};
    let here = Version::parse(CURRENT);
    match project.blok.as_deref().map(|v| (v, Version::parse(v))) {
        None => format!(
            "Note: blok.json does not say which BLOK release it is on; `blokctl upgrade --from \
             <version>` upgrades it to {CURRENT} and records it.\n"
        ),
        Some((raw, Some(v))) if Some(&v) < here.as_ref() => format!(
            "Note: this project is on BLOK {raw}; this blokctl is {CURRENT}. Run `blokctl upgrade`.\n"
        ),
        Some((raw, Some(v))) if Some(&v) > here.as_ref() => format!(
            "Note: this project is on BLOK {raw}, newer than this blokctl ({CURRENT}). Run \
             `blokctl upgrade` to install it.\n"
        ),
        _ => String::new(),
    }
}
