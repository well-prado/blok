//! Layer 1 & Layer 2 Marketplace commands (`install`, `publish`, `blocks list`, `add/upgrade/remove block`).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use blok_domain::{BlokError, ErrorCategory};
use blok_registry::{
    BlockInstallManifest, BlockTemplate, BuiltinCatalogFetcher, HttpRegistryClient,
    HttpRegistryConfig, LocalDirFetcher, PackageFetcher, PackageRef, add_block, block_features,
    builtin_block_catalog, feature_access, feature_verify_allow, find_builtin_block,
    install_package, installed_features, load_publishable_dir, remove_block, upgrade_block,
    with_features,
};

use crate::commands::blueprint::block_adapter;
use crate::commands::route_access::{name_rule, routes_to_name};
use crate::commands::scaffold::enable_runtime;
use crate::project::{BlokProjectConfig, load_project_units, write_dynamic_workflow_schema};

/// `blokctl install <@scope/pkg[@ver]>` — Layer 1 SRI-verified package installer (remote HTTP CDN, local mirror, or built-in).
pub async fn cmd_install(
    project_dir: &Path,
    package: &str,
    registry_dir: Option<&Path>,
    registry_url: Option<&str>,
    token: Option<&str>,
    require_provenance: bool,
) -> Result<String, BlokError> {
    let pkg_ref = PackageRef::parse(package)?;
    let report = if let Some(url) = registry_url {
        let mut cfg = HttpRegistryConfig::new(url);
        if let Some(tok) = token {
            cfg = cfg.with_token(tok);
        }
        let client = HttpRegistryClient::new(cfg)?;
        client
            .install_remote(project_dir, &pkg_ref, require_provenance)
            .await?
    } else if let Some(dir) = registry_dir {
        let fetcher = LocalDirFetcher::new(dir);
        install_package(project_dir, &pkg_ref, &fetcher, require_provenance)?
    } else {
        let fetcher: &dyn PackageFetcher = &BuiltinCatalogFetcher;
        install_package(project_dir, &pkg_ref, fetcher, require_provenance)?
    };
    let loaded = load_project_units(project_dir)?;
    let _ = write_dynamic_workflow_schema(project_dir, &loaded.contracts);
    Ok(format!(
        "Installed {}@{} ({}) [{}]\nLocked in {}.\n",
        report.locked.name,
        report.locked.version,
        report.locked.runtime,
        report.locked.integrity,
        report.lockfile_path.display()
    ))
}

/// `blokctl publish <dir> --registry-url <url> [--token <tok>]` — publishes an SRI-hashed Layer 1 package.
pub async fn cmd_publish(
    artifact_dir: &Path,
    registry_url: &str,
    token: Option<&str>,
) -> Result<String, BlokError> {
    let artifact = load_publishable_dir(artifact_dir)?;
    let mut cfg = HttpRegistryConfig::new(registry_url);
    if let Some(tok) = token {
        cfg = cfg.with_token(tok);
    }
    let client = HttpRegistryClient::new(cfg)?;
    let report = client.publish_artifact(&artifact).await?;
    Ok(format!(
        "Published {}@{} [{}] -> {}\n",
        report.name, report.version, report.integrity, report.registry_url
    ))
}

/// `blokctl blocks list` — lists all official ejectable modular blocks.
pub fn cmd_blocks_list() -> String {
    let mut out = String::from("Official Blok Modular Blocks (Layer 2 — ejectable source):\n");
    for block in builtin_block_catalog() {
        let _ = writeln!(
            &mut out,
            "  - {}@{}  [adapters: {}]\n      {}",
            block.name,
            block.version,
            block.supported_adapters.join(", "),
            block.description
        );
        for feature in block_features(&block.slug) {
            let _ = writeln!(
                &mut out,
                "      --with {}: {}",
                feature.name, feature.description
            );
        }
    }
    out
}

/// `blokctl add block <@blok/name> [--db memory|sql|drizzle] [--force]` — Layer 2 modular block eject.
pub fn cmd_add_block(
    project_dir: &Path,
    block_name: &str,
    adapter: &str,
    force: bool,
) -> Result<String, BlokError> {
    cmd_add_block_with(project_dir, block_name, adapter, &[], None, force)
}

/// `blokctl add block <@blok/name> [--db ..] [--with code,totp] [--force]`: the block with the
/// optional features named in `with` (ADR 0044). In a project with access rules (ADR 0060) its
/// routes that name none take `access`; without it nothing is written.
pub fn cmd_add_block_with(
    project_dir: &Path,
    block_name: &str,
    adapter: &str,
    with: &[String],
    access: Option<&str>,
    force: bool,
) -> Result<String, BlokError> {
    let template = find_builtin_block(block_name).ok_or_else(|| {
        let available: Vec<String> = builtin_block_catalog()
            .into_iter()
            .map(|b| b.name)
            .collect();
        BlokError::new(
            "block_not_found",
            format!(
                "Block \"{block_name}\" not found. Available blocks: {}.",
                available.join(", ")
            ),
            "cli.block",
            ErrorCategory::NotFound,
        )
    })?;
    let all = template.clone();
    let manifest = project_dir.join(format!("blocks/{}.block.json", all.slug));
    if !force && !with.is_empty() && manifest.is_file() {
        return add_features(project_dir, &all, adapter, (with, access), &manifest);
    }
    let template = with_features(&all, adapter, with)?;
    let command = format!("blokctl add block {} --db {adapter}", all.name);
    let files = template.files_for(adapter);
    let routes = routes_to_name(project_dir, &files, access, &command)?;
    let report = add_block(project_dir, &template, adapter, force)?;
    let named = name_rule(project_dir, &routes, access)?;
    accept_findings(project_dir, &all.slug, with)?;
    let mut access_note = add_feature_access(project_dir, &all.slug, with)?;
    let loaded = load_after_rules(project_dir, &mut access_note)?;
    let _ = write_dynamic_workflow_schema(project_dir, &loaded.contracts);
    let mut out = format!(
        "Ejected {}@{} (adapter: {adapter}) -> {} file(s) written, manifest at {}.\n",
        report.manifest.name,
        report.manifest.version,
        report.written_files.len(),
        report.manifest_path.display()
    );
    out.push_str(&named);
    out.push_str(&migrations_note(&report.written_files));
    out.push_str(&access_note);
    out.push_str(&needed_blocks_note(&template, adapter, &loaded.contracts));
    let left: Vec<&str> = block_features(&all.slug)
        .iter()
        .filter(|f| !with.iter().any(|w| w == f.name))
        .map(|f| f.name)
        .collect();
    if !left.is_empty() && adapter != "memory" {
        let _ = writeln!(
            out,
            "Optional: --with {} (`blokctl blocks list` describes them).",
            left.join(",")
        );
    }
    if let Some(runtime) = enable_block_runtime(project_dir, &template.required_runtimes) {
        let _ = writeln!(
            out,
            "Enabled {runtime} in blok.json: the block's handlers need it (`blokctl doctor` now checks its toolchain)."
        );
    }
    Ok(out)
}

/// `blokctl add block <@blok/name> --with <feature>` on a block the project already has: adds
/// the feature's files beside the ones there (a 3-way merge like `upgrade block`, so edits stay),
/// keeping the adapter and the features it has. No `--force` needed, nothing is overwritten.
fn add_features(
    project_dir: &Path,
    all: &blok_registry::BlockTemplate,
    adapter: &str,
    (with, access): (&[String], Option<&str>),
    manifest: &Path,
) -> Result<String, BlokError> {
    let installed = BlockInstallManifest::load(manifest)?;
    // `--db` defaults to memory: only another adapter named on purpose is refused.
    if adapter != installed.adapter && adapter != "memory" {
        return Err(BlokError::invalid_input(
            format!(
                "{} is already ejected with --db {}; add features with that adapter (or remove the block first).",
                all.name, installed.adapter
            ),
            "cli.block",
        ));
    }
    let mut features = installed_features(&all.slug, installed.files.keys());
    let new: Vec<String> = with
        .iter()
        .filter(|w| !features.contains(w))
        .cloned()
        .collect();
    if new.is_empty() {
        return Ok(format!(
            "{} already has --with {}: nothing to add.\n",
            all.name,
            with.join(",")
        ));
    }
    features.extend(new.iter().cloned());
    let template = with_features(all, &installed.adapter, &features)?;
    let command = format!("blokctl add block {} --with {}", all.name, new.join(","));
    let mut files = template.files_for(&installed.adapter);
    files.retain(|file| !installed.files.contains_key(&file.relative_path));
    let routes = routes_to_name(project_dir, &files, access, &command)?;
    let report = upgrade_block(project_dir, &all.slug, &template)?;
    let named = name_rule(project_dir, &routes, access)?;
    accept_findings(project_dir, &all.slug, &new)?;
    let mut access_note = add_feature_access(project_dir, &all.slug, &new)?;
    let loaded = load_after_rules(project_dir, &mut access_note)?;
    let _ = write_dynamic_workflow_schema(project_dir, &loaded.contracts);
    let mut out = format!(
        "Added --with {} to {}@{}: {} file(s) written.\n",
        new.join(","),
        all.name,
        report.to_version,
        report.added.len()
    );
    if report.from_version != report.to_version {
        let _ = writeln!(
            out,
            "Upgraded {} -> {} on the way: {} auto-merged, {} conflict(s).",
            report.from_version,
            report.to_version,
            report.merged_auto.len(),
            report.conflicts.len()
        );
    }
    out.push_str(&named);
    out.push_str(&migrations_note(&report.added));
    out.push_str(&access_note);
    out.push_str(&needed_blocks_note(
        &template,
        &installed.adapter,
        &loaded.contracts,
    ));
    Ok(out)
}

/// Accepts in blok.json `verifyAllow` what `blokctl check` would say of the new features' workflows
/// that they do on purpose.
fn accept_findings(project_dir: &Path, slug: &str, with: &[String]) -> Result<(), BlokError> {
    let meant = feature_verify_allow(slug, with);
    if meant.is_empty() {
        return Ok(());
    }
    let mut project = BlokProjectConfig::load(project_dir)?;
    for (workflow, rule) in meant {
        let rules = project
            .verify_allow
            .entry((*workflow).to_owned())
            .or_default();
        if !rules.iter().any(|r| r == rule) {
            rules.push((*rule).to_owned());
        }
    }
    project.save(project_dir)
}

/// Writes the access rules the new features' routes name into blok.json (ADR 0060), keeping a rule
/// the app already has under that name; says what was added and what every other route needs now.
fn add_feature_access(
    project_dir: &Path,
    slug: &str,
    with: &[String],
) -> Result<String, BlokError> {
    let Some(text) = feature_access(slug, with) else {
        return Ok(String::new());
    };
    let rules: BTreeMap<String, blok_domain::AccessRule> = serde_json::from_str(text)
        .map_err(|e| BlokError::unexpected(format!("The rules of {slug}: {e}"), "cli.block"))?;
    let mut project = BlokProjectConfig::load(project_dir)?;
    let (mut added, mut kept) = (Vec::new(), Vec::new());
    for (name, rule) in rules {
        match project.access.get(&name) {
            Some(own) if *own != rule => kept.push(name),
            Some(_) => {}
            None => {
                added.push(name.clone());
                project.access.insert(name, rule);
            }
        }
    }
    let mut out = String::new();
    if !added.is_empty() {
        project.save(project_dir)?;
        let _ = writeln!(
            out,
            "Access rules in blok.json: {}. Every http route and MCP tool now names one in its trigger's \"auth\": {{ \"access\": .. }}; `blokctl check` lists those that do not.",
            added.join(", ")
        );
    }
    if !kept.is_empty() {
        let _ = writeln!(
            out,
            "WARNING: blok.json already has its own access rule {}, and it was kept. The block's routes use that name: see docs/guides/auth-tenants.md for what each must check.",
            kept.join(", ")
        );
    }
    Ok(out)
}

/// The project after `add block`. New access rules (`note`) stop it from loading until the app's own
/// routes name one: the block is there, so what is left to do goes in the note.
fn load_after_rules(
    project_dir: &Path,
    note: &mut String,
) -> Result<crate::project::LoadedProject, BlokError> {
    match load_project_units(project_dir) {
        Err(e) if !note.is_empty() => {
            let _ = writeln!(note, "Left to do: {}", e.message);
            Ok(crate::project::LoadedProject::default())
        }
        loaded => loaded,
    }
}

/// The official blocks whose nodes the block's workflows call (`@blok/privacy` appends to
/// `@blok/audit`) and that the project does not have yet: `blokctl check` fails until it does.
fn needed_blocks_note(
    template: &blok_registry::BlockTemplate,
    adapter: &str,
    contracts: &std::collections::BTreeMap<String, blok_domain::NodeContract>,
) -> String {
    // `queue/enqueue@1` is BLOK's own node, not `@blok/queue`'s.
    let contracts = &crate::project::with_system_contracts(contracts);
    let mut needed = std::collections::BTreeSet::new();
    for file in template.files_for(adapter) {
        if !file.relative_path.starts_with("workflows/") {
            continue;
        }
        let Ok(wf) = serde_json::from_str::<serde_json::Value>(&file.content) else {
            continue;
        };
        let steps = wf["steps"].as_array().map_or(&[][..], Vec::as_slice);
        for node in steps.iter().filter_map(|s| s["node"].as_str()) {
            let family = node.split('/').next().unwrap_or_default();
            if family != template.slug
                && !contracts.contains_key(node)
                && find_builtin_block(family).is_some()
            {
                needed.insert(format!("@blok/{family}"));
            }
        }
    }
    needed.iter().fold(String::new(), |mut out, name| {
        let (name, adapter) = block_adapter(name);
        let _ = writeln!(
            out,
            "Needs {name}: its workflows call it. Run `blokctl add block {name} --db {adapter}`."
        );
        out
    })
}

/// The block's handlers run on any one of `required` (e.g. Node.js or Bun). When the project
/// enables none of them, enables the first, so `doctor`, `serve` and `deploy` account for it.
pub(crate) fn enable_block_runtime<'a>(
    project_dir: &Path,
    required: &'a [String],
) -> Option<&'a str> {
    let project = BlokProjectConfig::load(project_dir).ok()?;
    if required
        .iter()
        .any(|rt| project.runtimes.enabled.contains_key(rt))
    {
        return None;
    }
    let first = required.first()?;
    enable_runtime(project_dir, first).then_some(first.as_str())
}

/// `blokctl upgrade block <@blok/name>` — Layer 2 3-way merge upgrade. Fails with
/// `upgrade_conflicts` (the report as its message) when files are left for the developer.
pub fn cmd_upgrade_block(project_dir: &Path, block_name: &str) -> Result<String, BlokError> {
    let (out, needs_you) = upgrade_one_block(project_dir, block_name)?;
    if needs_you > 0 {
        return Err(upgrade_conflicts(&out, needs_you));
    }
    Ok(out)
}

/// The error `blokctl upgrade` ends with when `count` files are left with conflicts.
pub(crate) fn upgrade_conflicts(report: &str, count: usize) -> BlokError {
    BlokError::new(
        "upgrade_conflicts",
        format!("{report}{count} file(s) left with a conflict (listed above as CONFLICT)."),
        "cli.upgrade",
        ErrorCategory::Conflict,
    )
    .with_remediation(
        "Resolve the <<<<<<< markers, merge each new version in .blok/upgrade/ where you moved \
         the file (then delete it), and run `blokctl check`.",
    )
}

/// Upgrades one block: its report, and how many files are left for the developer.
pub(crate) fn upgrade_one_block(
    project_dir: &Path,
    block_name: &str,
) -> Result<(String, usize), BlokError> {
    let template = find_builtin_block(block_name).ok_or_else(|| {
        BlokError::new(
            "block_not_found",
            format!("Block \"{block_name}\" not found in catalog."),
            "cli.block",
            ErrorCategory::NotFound,
        )
    })?;
    // Only the optional features the project already has (ADR 0044): an upgrade adds no route.
    let installed = BlockInstallManifest::load(
        &project_dir.join(format!("blocks/{}.block.json", template.slug)),
    )?;
    let features = installed_features(&template.slug, installed.files.keys());
    let template = with_features(&template, &installed.adapter, &features)?;
    let report = upgrade_block(project_dir, &template.slug, &template)?;
    // A file left with conflict markers does not parse: the schema waits for the next check.
    if let Ok(loaded) = load_project_units(project_dir) {
        let _ = write_dynamic_workflow_schema(project_dir, &loaded.contracts);
    }
    let mut out = report.summary(&template.name);
    out.push_str(&migrations_note(&report.added));
    let manifest = BlockInstallManifest::load(
        &project_dir.join(format!("blocks/{}.block.json", template.slug)),
    )?;
    if moved_to_database(&report.from_version, &template, &manifest.adapter)
        && project_dir.join(".blok/blocks.sqlite").is_file()
    {
        out.push_str(
            "Note: this block now keeps its rows in the project database (blokctl dev: .blok/dev.sqlite, \
             blokctl serve: --db / DATABASE_URL). Rows already in .blok/blocks.sqlite are not copied.\n",
        );
    }
    Ok((out, report.needs_you()))
}

/// Blocks before 2.0.0 (ADR 0020) kept their rows in `.blok/blocks.sqlite`; from 2.x they move nothing.
fn moved_to_database(from_version: &str, template: &BlockTemplate, adapter: &str) -> bool {
    let was_before_ctx_sql = from_version
        .split('.')
        .next()
        .and_then(|major| major.parse::<u32>().ok())
        .is_some_and(|major| major < 2);
    was_before_ctx_sql
        && template
            .files_for(adapter)
            .iter()
            .any(|f| f.content.contains("ctx.sql("))
}

/// Names the migrations a block just ejected (its tables, ADR 0044) and when they apply.
fn migrations_note(written: &[String]) -> String {
    let migrations: Vec<&str> = written
        .iter()
        .map(String::as_str)
        .filter(|f| f.starts_with("migrations/"))
        .collect();
    if migrations.is_empty() {
        return String::new();
    }
    format!(
        "Added {}: the block's tables, applied at the next `blokctl dev`/`serve` boot or by `blokctl migrate up`.\n",
        migrations.join(", ")
    )
}

/// `blokctl remove block <@blok/name> [--force]` — safe removal protecting edited files.
pub fn cmd_remove_block(
    project_dir: &Path,
    block_name: &str,
    force: bool,
) -> Result<String, BlokError> {
    let slug = block_name
        .strip_prefix("@blok/")
        .unwrap_or(block_name)
        .to_owned();
    let report = remove_block(project_dir, &slug, force)?;
    Ok(format!(
        "Removed {} file(s); kept {} user-modified file(s).\n",
        report.removed_files.len(),
        report.kept_modified.len()
    ))
}
