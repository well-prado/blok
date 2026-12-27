//! Blueprints: whole systems made of BLOK's parts, created with one command,
//! `blokctl new <app> --blueprint <name>`. A blueprint (`blueprint.json`, format 1) names the
//! runtimes, the `@blok` blocks, catalog connectors, recipes and nodes, the entities to serve as
//! CRUD APIs (`resources`), the page app, observability, the deploy target and the setup left to
//! do. The official ones ship in the binary; a catalog's come from its `index.json` `blueprints`
//! (`--from`), each with an optional `files/` folder copied into the app. The app keeps what was
//! made as its own code, and `blok.lock` pins the blueprint it came from.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Component, Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory};
use blok_engine::HostBinaryProbe;
use blok_registry::{BlokLockfile, LockedConnector, compute_digest, find_builtin_block};
use serde::Deserialize;
use serde_json::Value;

use crate::commands::blueprint_pages::write_pages;
use crate::commands::blueprint_resources::{Resource, validate_resources, write_resources};
use crate::commands::catalog::{
    Cloned, catalog_blueprint, catalog_blueprints, cmd_add_connector, cmd_add_recipe,
};
use crate::commands::client::cmd_add_spa;
use crate::commands::deploy::cmd_deploy_init;
use crate::commands::marketplace::cmd_add_block;
use crate::commands::obs::cmd_obs_add;
use crate::commands::runtime::cmd_init;
use crate::commands::workflow::cmd_check;
use crate::project::{BlokProjectConfig, cli_io};

/// The blueprint format this binary reads.
pub const FORMAT: u32 = 1;

/// Official blueprints, built in: `(name, blueprint.json)`.
const BUILTIN: [(&str, &str); 4] = [
    ("api", include_str!("../../blueprints/api.json")),
    ("saas", include_str!("../../blueprints/saas.json")),
    (
        "internal-tool",
        include_str!("../../blueprints/internal-tool.json"),
    ),
    (
        "event-pipeline",
        include_str!("../../blueprints/event-pipeline.json"),
    ),
];

/// `blueprint.json`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Blueprint {
    #[serde(rename = "$schema", default)]
    pub schema: Option<String>,
    pub blueprint: u32,
    pub name: String,
    pub version: String,
    pub description: String,
    #[serde(default)]
    pub runtimes: Vec<String>,
    /// `@blok/*` blocks, on the project database (`sql`) when they keep data, else on their first
    /// adapter; `@blok/mail:smtp` picks one.
    #[serde(default)]
    pub blocks: Vec<String>,
    #[serde(default)]
    pub connectors: Vec<String>,
    #[serde(default)]
    pub recipes: Vec<String>,
    /// Catalog nodes (`domain/name@N`), added once the node catalog serves them.
    #[serde(default)]
    pub nodes: Vec<String>,
    #[serde(default)]
    pub resources: Vec<Resource>,
    #[serde(default)]
    pub spa: bool,
    #[serde(default)]
    pub observability: Option<Observability>,
    /// A `blokctl deploy init` target: `keda`, `cloudrun`, `fly`, `aws-lambda`, `azure`, `compose` or `systemd`.
    #[serde(default)]
    pub deploy: Option<String>,
    /// Files the blueprint adds itself, by path: a string is written as it is, anything else as
    /// JSON (a workflow, a contract, a schema).
    #[serde(default)]
    pub files: BTreeMap<String, Value>,
    /// Names added to `blok.json` `env` (what `${env.NAME}` may read).
    #[serde(default)]
    pub env: Vec<String>,
    /// What is left for a person to do, printed at the end.
    #[serde(default)]
    pub setup: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observability {
    pub modules: Vec<String>,
    #[serde(default)]
    pub tier: Option<String>,
}

fn fail(code: &str, message: String, category: ErrorCategory) -> BlokError {
    BlokError::new(code, message, "cli.blueprint", category)
}

/// Reads and checks a `blueprint.json`.
pub fn parse_blueprint(text: &str, source: &str) -> Result<Blueprint, BlokError> {
    let blueprint: Blueprint = serde_json::from_str(text).map_err(|e| {
        let msg = format!("{source} is not a blueprint: {e}");
        fail("blueprint_invalid", msg, ErrorCategory::Validation)
    })?;
    if blueprint.blueprint != FORMAT {
        let msg = format!(
            "{source} is blueprint format {}; this blokctl reads format {FORMAT}.",
            blueprint.blueprint
        );
        return Err(fail("blueprint_format", msg, ErrorCategory::Validation)
            .with_remediation("Upgrade blokctl (`blokctl upgrade`), or use an older blueprint."));
    }
    validate_resources(&blueprint.resources)?;
    if let Some(rel) = blueprint.files.keys().find(|rel| !plain_path(rel)) {
        let msg = format!("{source}: file {rel} is not a plain relative path.");
        return Err(fail("blueprint_file", msg, ErrorCategory::Validation));
    }
    Ok(blueprint)
}

/// A blueprint ready to apply: what it is, the files it adds, and where it came from.
struct Resolved {
    blueprint: Blueprint,
    text: String,
    files: Option<PathBuf>,
    source: String,
    /// The clone `files` is in, which lives as long as this.
    _cloned: Option<Cloned>,
}

/// A built-in blueprint by name, else the catalog's (`--from`, `BLOK_CATALOG`, the official one).
fn resolve(spec: &str, from: Option<&str>) -> Result<Resolved, BlokError> {
    let builtin = BUILTIN.iter().find(|(name, _)| *name == spec);
    if let (Some((name, text)), None) = (builtin, from) {
        let source = format!("blokctl (built in: {name})");
        return Ok(Resolved {
            blueprint: parse_blueprint(text, &source)?,
            text: (*text).to_owned(),
            files: None,
            source,
            _cloned: None,
        });
    }
    let found = catalog_blueprint(from, spec)?;
    Ok(Resolved {
        blueprint: parse_blueprint(&found.text, &found.source)?,
        text: found.text,
        files: found.files,
        source: found.source,
        _cloned: found.cloned,
    })
}

/// `blokctl blueprints list [--from <catalog>]`.
pub fn cmd_blueprints_list(from: Option<&str>) -> Result<String, BlokError> {
    let mut out = String::new();
    if from.is_none() {
        out.push_str("Official blueprints (built in): blokctl new <app> --blueprint <name>\n");
        for (name, text) in BUILTIN {
            let bp = parse_blueprint(text, name)?;
            let _ = writeln!(out, "  - {name}@{}\n      {}", bp.version, bp.description);
        }
        return Ok(out);
    }
    let (entries, source) = catalog_blueprints(from)?;
    let _ = writeln!(out, "Blueprints in {source}:");
    for entry in entries {
        let field = |key: &str| entry.get(key).and_then(|v| v.as_str()).unwrap_or("");
        let _ = writeln!(
            out,
            "  - {}@{}\n      {}",
            field("name"),
            field("version"),
            field("description")
        );
    }
    Ok(out)
}

/// `blokctl blueprints show <name> [--from <catalog>]`: what `new --blueprint` would make.
pub fn cmd_blueprints_show(spec: &str, from: Option<&str>) -> Result<String, BlokError> {
    let resolved = resolve(spec, from)?;
    let bp = &resolved.blueprint;
    let mut out = format!(
        "{}@{} ({})\n  {}\n",
        bp.name, bp.version, resolved.source, bp.description
    );
    let list = |items: &[String]| {
        if items.is_empty() {
            "-".to_owned()
        } else {
            items.join(", ")
        }
    };
    let resources: Vec<String> = bp
        .resources
        .iter()
        .map(|r| format!("{} ({})", r.name, r.fields.join(", ")))
        .collect();
    let obs = bp.observability.as_ref().map(|o| o.modules.clone());
    let _ = writeln!(out, "  runtimes:      {}", list(&bp.runtimes));
    let _ = writeln!(out, "  blocks:        {}", list(&bp.blocks));
    let _ = writeln!(out, "  connectors:    {}", list(&bp.connectors));
    let _ = writeln!(out, "  recipes:       {}", list(&bp.recipes));
    let _ = writeln!(out, "  nodes:         {}", list(&bp.nodes));
    let _ = writeln!(out, "  resources:     {}", list(&resources));
    let _ = writeln!(
        out,
        "  page app:      {}",
        if bp.spa { "yes" } else { "no" }
    );
    let _ = writeln!(out, "  observability: {}", list(&obs.unwrap_or_default()));
    let _ = writeln!(
        out,
        "  deploy:        {}",
        bp.deploy.as_deref().unwrap_or("-")
    );
    if resolved.files.is_some() {
        out.push_str("  files:         its own files/ folder\n");
    }
    Ok(out)
}

/// What `blokctl new <app> --blueprint <name>` is asked for.
#[derive(Debug)]
pub struct NewApp<'a> {
    pub name: &'a str,
    pub blueprint: &'a str,
    pub from: Option<&'a str>,
    pub force: bool,
}

/// `blokctl new <app> --blueprint <name>`: `init`, then every part of the blueprint in order,
/// then `blokctl check`.
pub async fn cmd_new_app(
    base_dir: &Path,
    app: &NewApp<'_>,
    probe: &dyn HostBinaryProbe,
) -> Result<String, BlokError> {
    let resolved = resolve(app.blueprint, app.from)?;
    let bp = &resolved.blueprint;
    let project_dir = app_dir(base_dir, app.name);
    let fresh = !project_dir.join("blok.json").exists();
    let mut out = cmd_init(base_dir, app.name, &bp.runtimes, app.force, probe)?;
    if fresh {
        drop_starter(&project_dir);
    }
    let _ = writeln!(
        out,
        "\nBlueprint {}@{} from {}:",
        bp.name, bp.version, resolved.source
    );
    out.push_str(&add_parts(&project_dir, bp, app.from)?);
    if let Some(files) = &resolved.files {
        let written = copy_files(files, &project_dir, app.force)?;
        let _ = writeln!(out, "Copied {written} file(s) of the blueprint's own.");
    }
    out.push_str(&finish_app(&project_dir, &resolved)?);
    out.push_str(&check_line(&project_dir).await);
    for step in &bp.setup {
        let _ = writeln!(out, "Next: {step}");
    }
    let _ = writeln!(
        out,
        "Next: cd {} && blokctl dev",
        project_dir.file_name().map_or_else(
            || project_dir.display().to_string(),
            |n| n.to_string_lossy().into_owned()
        )
    );
    Ok(out)
}

/// `init`'s hello-world route and node: a blueprint's app starts from its own parts.
fn drop_starter(dir: &Path) {
    for starter in ["workflows/v1/hello", "nodes/v1/greet"] {
        let _ = std::fs::remove_dir_all(dir.join(starter));
    }
}

fn app_dir(base_dir: &Path, name: &str) -> PathBuf {
    if name == "." {
        base_dir.to_path_buf()
    } else {
        base_dir.join(name)
    }
}

/// Blocks, catalog parts, resources and the page app.
fn add_parts(dir: &Path, bp: &Blueprint, from: Option<&str>) -> Result<String, BlokError> {
    let mut out = String::new();
    for block in &bp.blocks {
        let (name, adapter) = block_adapter(block);
        out.push_str(&cmd_add_block(dir, name, &adapter, false)?);
    }
    for connector in &bp.connectors {
        out.push_str(&cmd_add_connector(dir, connector, from, false)?);
    }
    for recipe in &bp.recipes {
        out.push_str(&cmd_add_recipe(dir, recipe, from, None, false)?);
    }
    for node in &bp.nodes {
        let _ = writeln!(
            out,
            "Pending: catalog node {node} (this blokctl cannot add catalog nodes yet; write it or upgrade blokctl)."
        );
    }
    if !bp.files.is_empty() {
        let written = write_inline_files(dir, &bp.files)?;
        let _ = writeln!(out, "Wrote {written} file(s) the blueprint carries.");
    }
    if !bp.resources.is_empty() {
        out.push_str(&write_resources(dir, &bp.name, &bp.resources)?);
    }
    if bp.spa {
        out.push_str(&cmd_add_spa(dir, false)?);
        if bp.blocks.iter().any(|b| block_adapter(b).0 == "@blok/auth") {
            out.push_str(&write_pages(dir, &bp.name, &bp.resources)?);
        }
    }
    Ok(out)
}

/// `@blok/mail:smtp` names its adapter; otherwise the project database (`sql`) when the block
/// keeps data there, else the block's first adapter.
pub(crate) fn block_adapter(entry: &str) -> (&str, String) {
    if let Some((name, adapter)) = entry.split_once(':') {
        return (name, adapter.to_owned());
    }
    let adapters = find_builtin_block(entry).map(|b| b.supported_adapters);
    let adapters = adapters.unwrap_or_default();
    let adapter = if adapters.iter().any(|a| a == "sql") {
        "sql".to_owned()
    } else {
        adapters
            .first()
            .cloned()
            .unwrap_or_else(|| "sql".to_owned())
    };
    (entry, adapter)
}

/// Observability, deploy files, `env` and the lock.
fn finish_app(dir: &Path, resolved: &Resolved) -> Result<String, BlokError> {
    let bp = &resolved.blueprint;
    let mut out = String::new();
    if let Some(obs) = &bp.observability {
        let tier = obs.tier.as_deref().unwrap_or("lite");
        for module in &obs.modules {
            out.push_str(&cmd_obs_add(dir, module, tier, None, 3000)?);
        }
    }
    if let Some(target) = &bp.deploy {
        out.push_str(&cmd_deploy_init(dir, target, None, None, None, false)?);
    }
    if !bp.env.is_empty() {
        let mut project = BlokProjectConfig::load(dir)?;
        for name in &bp.env {
            if !project.env.contains(name) {
                project.env.push(name.clone());
            }
        }
        project.save(dir)?;
    }
    let lock_path = dir.join("blok.lock");
    let mut lock = BlokLockfile::load_or_default(&lock_path)?;
    lock.blueprints.insert(
        bp.name.clone(),
        LockedConnector {
            version: bp.version.clone(),
            source: resolved.source.clone(),
            integrity: compute_digest(resolved.text.as_bytes()),
            about: None,
        },
    );
    lock.save(&lock_path)?;
    Ok(out)
}

/// `blokctl check` on the new app: a blueprint whose app does not check is a bug in it.
async fn check_line(dir: &Path) -> String {
    match cmd_check(dir).await {
        Ok(_) => "blokctl check: every workflow checks.\n".to_owned(),
        Err(e) => format!(
            "blokctl check found problems (fix them, or report the blueprint):\n{}\n",
            e.message
        ),
    }
}

fn plain_path(rel: &str) -> bool {
    let mut parts = Path::new(rel).components().peekable();
    parts.peek().is_some() && parts.all(|c| matches!(c, Component::Normal(_)))
}

/// The blueprint's own `files`, each at a plain relative path the app does not have yet.
fn write_inline_files(dir: &Path, files: &BTreeMap<String, Value>) -> Result<usize, BlokError> {
    for (rel, content) in files {
        let plain = Path::new(rel)
            .components()
            .all(|c| matches!(c, Component::Normal(_)));
        if !plain || dir.join(rel).exists() {
            let msg = format!(
                "The blueprint's file {rel} is not a plain relative path, or the app already has it."
            );
            return Err(fail("blueprint_file", msg, ErrorCategory::Validation));
        }
        let text = match content {
            Value::String(text) => text.clone(),
            json => format!(
                "{}\n",
                serde_json::to_string_pretty(json).unwrap_or_default()
            ),
        };
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| cli_io("create folder", &e))?;
        }
        std::fs::write(&path, text).map_err(|e| cli_io("write blueprint file", &e))?;
    }
    Ok(files.len())
}

/// Copies the blueprint's `files/` into the app; a file the app has is kept unless `force`.
fn copy_files(from: &Path, to: &Path, force: bool) -> Result<usize, BlokError> {
    let mut stack = vec![from.to_path_buf()];
    let mut written = 0;
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).map_err(|e| cli_io("read blueprint files", &e))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            let Ok(rel) = path.strip_prefix(from) else {
                continue;
            };
            if rel.components().any(|c| !matches!(c, Component::Normal(_))) {
                continue;
            }
            let target = to.join(rel);
            if target.exists() && !force {
                continue;
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(|e| cli_io("create folder", &e))?;
            }
            std::fs::copy(&path, &target).map_err(|e| cli_io("copy blueprint file", &e))?;
            written += 1;
        }
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_builtin_blueprint_parses() {
        for (name, text) in BUILTIN {
            let bp = parse_blueprint(text, name).expect("parses");
            assert_eq!(bp.name, name);
        }
    }

    #[test]
    fn an_unknown_key_or_format_is_refused() {
        let unknown = r#"{"blueprint":1,"name":"x","version":"1","description":"d","extra":1}"#;
        assert!(parse_blueprint(unknown, "t").is_err());
        let future = r#"{"blueprint":2,"name":"x","version":"1","description":"d"}"#;
        let err = parse_blueprint(future, "t").unwrap_err();
        assert_eq!(err.code, "blueprint_format");
    }
}
