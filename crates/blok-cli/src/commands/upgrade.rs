//! `blokctl upgrade`: one command to move a project to the newest BLOK 3 release.
//!
//! 1. `blokctl` itself: the newest release (or `--to`) replaces the running binary after its
//!    SHA-256 checks out, and the new binary carries on with the project, since the new blocks,
//!    guides and deploy files are compiled into it.
//! 2. The project: the notes of every release since the one `blok.json` names (`"blok"`), the
//!    ejected `@blok/*` blocks and catalog connectors (3-way merge), the files `blokctl`
//!    generated (`AGENTS.md`, `CLAUDE.md`, the `deploy init` files; merged, see `managed`), the
//!    `@blokjs/*` packages, then `blokctl check`. `--check` reports all of it and writes nothing.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory};
use blok_registry::{
    BlockInstallManifest, BlockTemplate, block_is_current, find_builtin_block, installed_features,
    with_features,
};
use serde_json::Value;

use crate::agent_docs::PROJECT_AGENT_DOCS;
use crate::commands::catalog::upgrade_connectors;
use crate::commands::deploy::{DeploySettings, render_deploy_files};
use crate::commands::managed::{Refresh, refresh};
use crate::commands::marketplace::{upgrade_conflicts, upgrade_one_block};
use crate::commands::release_notes::{CHANGELOG, CURRENT, Version, notes_between, render_notes};
use crate::commands::self_update::{self, Release};
use crate::commands::workflow::cmd_check_with;
use crate::project::BlokProjectConfig;

/// `blokctl upgrade` flags.
#[derive(Debug, Clone, Default)]
pub struct UpgradeOptions {
    /// Report what would change; write nothing.
    pub check: bool,
    /// Upgrade the project with this `blokctl`, without looking for a newer one.
    pub no_self: bool,
    /// The release to move to (default: the newest).
    pub to: Option<String>,
    /// The BLOK version the project is on, when `blok.json` does not say.
    pub from: Option<String>,
    /// Leave catalog connectors as they are (no catalog fetch).
    pub skip_connectors: bool,
    /// Catalog folder or git URL for the connectors (as `--from` of `upgrade connector`).
    pub catalog: Option<String>,
    /// The Postgres server the check describes `queries/*.sql` on, as `blokctl check --db`.
    pub db: Option<String>,
}

fn fail(code: &str, message: String, category: ErrorCategory) -> BlokError {
    BlokError::new(code, message, "cli.upgrade", category)
}

/// `blokctl upgrade`.
pub async fn cmd_upgrade(project_dir: &Path, opts: &UpgradeOptions) -> Result<String, BlokError> {
    let mut out = String::new();
    if !opts.no_self {
        match upgrade_self(opts, &mut out).await? {
            SelfStep::Installed(exe) => {
                out.push_str(&relaunch(&exe, project_dir, opts)?);
                return Ok(out);
            }
            SelfStep::Stop => return Ok(out),
            SelfStep::Continue => {}
        }
    }
    if !project_dir.join("blok.json").is_file() {
        let _ = writeln!(
            out,
            "No blok.json in {}: run it in a BLOK project to upgrade the project too.",
            project_dir.display()
        );
        return Ok(out);
    }
    out.push_str(&upgrade_project(project_dir, opts).await?);
    Ok(out)
}

enum SelfStep {
    /// A newer `blokctl` is installed: it upgrades the project.
    Installed(PathBuf),
    /// `--check` found a newer release: its notes are shown, nothing more to report.
    Stop,
    /// This `blokctl` is the release asked for (or none could be found): go on with it.
    Continue,
}

async fn upgrade_self(opts: &UpgradeOptions, out: &mut String) -> Result<SelfStep, BlokError> {
    let client = self_update::http_client()?;
    let current = self_update::current();
    let release = match self_update::resolve(&client, opts.to.as_deref()).await {
        Ok(release) => release,
        Err(e) if opts.to.is_none() => {
            let _ = writeln!(
                out,
                "Could not look for a newer blokctl ({}); upgrading the project with {CURRENT}.",
                e.message
            );
            return Ok(SelfStep::Continue);
        }
        Err(e) => return Err(e),
    };
    if current.as_ref() == Some(&release.version) {
        let _ = writeln!(out, "blokctl {CURRENT} is the latest release.");
        return Ok(SelfStep::Continue);
    }
    if current.as_ref().is_some_and(|c| *c > release.version) {
        return Err(fail(
            "upgrade_would_downgrade",
            format!("blokctl is {CURRENT}, newer than {}.", release.version),
            ErrorCategory::Validation,
        )
        .with_remediation(
            "To install an older blokctl: BLOK_VERSION=<tag> sh install.sh (from the repo).",
        ));
    }
    if opts.check {
        report_available(&client, &release, out).await;
        return Ok(SelfStep::Stop);
    }
    if std::env::var_os("BLOKCTL_NPM").is_some() {
        let _ = writeln!(
            out,
            "This blokctl came from npm, which keeps it. For {0}: `npx blokctl@{0} upgrade`.",
            release.version
        );
        return Ok(SelfStep::Stop);
    }
    let exe = self_update::install(&client, &release).await?;
    let _ = writeln!(
        out,
        "blokctl {CURRENT} -> {} installed at {} (SHA-256 checked).",
        release.version,
        exe.display()
    );
    Ok(SelfStep::Installed(exe))
}

/// `--check` with a newer release out: what it brings, from its own changelog.
async fn report_available(client: &reqwest::Client, release: &Release, out: &mut String) {
    let _ = writeln!(
        out,
        "blokctl {} is out (this one is {CURRENT}). `blokctl upgrade` installs it and upgrades \
         the project.",
        release.version
    );
    let from = self_update::current();
    if let Some(log) = self_update::fetch_changelog(client, release).await {
        let notes = render_notes(&notes_between(&log, from.as_ref(), &release.version));
        if !notes.is_empty() {
            let _ = writeln!(out, "What to know before upgrading:\n{notes}");
        }
    }
}

/// Runs the new `blokctl` on the project, since this process still holds the old blocks,
/// guides and templates.
fn relaunch(exe: &Path, project_dir: &Path, opts: &UpgradeOptions) -> Result<String, BlokError> {
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--cwd")
        .arg(project_dir)
        .args(["upgrade", "--no-self"]);
    if let Some(from) = &opts.from {
        cmd.args(["--from", from]);
    }
    if opts.skip_connectors {
        cmd.arg("--skip-connectors");
    }
    if let Some(catalog) = &opts.catalog {
        cmd.args(["--catalog", catalog]);
    }
    if let Some(db) = &opts.db {
        cmd.args(["--db", db]);
    }
    let output = cmd.output().map_err(|e| {
        let msg = format!("Installed {}, but could not run it: {e}", exe.display());
        fail("upgrade_relaunch_failed", msg, ErrorCategory::Configuration)
    })?;
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    if output.status.success() {
        return Ok(stdout);
    }
    Err(fail(
        "upgrade_project_failed",
        format!(
            "blokctl was upgraded, but upgrading the project failed:\n{stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        ),
        ErrorCategory::Configuration,
    )
    .with_remediation("Fix it and run `blokctl upgrade` again: what was done stays done."))
}

/// The project half, with the blocks, guides and templates of this `blokctl`.
pub(crate) async fn upgrade_project(
    project_dir: &Path,
    opts: &UpgradeOptions,
) -> Result<String, BlokError> {
    let apply = !opts.check;
    let db = opts.db.as_deref();
    let project = BlokProjectConfig::load(project_dir)?;
    let to = Version::parse(CURRENT)
        .ok_or_else(|| BlokError::unexpected("blokctl has no semver version", "cli.upgrade"))?;
    let from_raw = opts.from.clone().or_else(|| project.blok.clone());
    let from = from_raw.as_deref().and_then(Version::parse);
    if from.as_ref().is_some_and(|f| *f > to) {
        return Err(fail(
            "project_newer_than_blokctl",
            format!(
                "{} is on BLOK {}, newer than this blokctl ({CURRENT}).",
                project.name,
                from_raw.unwrap_or_default()
            ),
            ErrorCategory::Configuration,
        )
        .with_remediation(
            "Run `blokctl upgrade` (without --no-self) to install the newer blokctl.",
        ));
    }
    let mut out = header(&project, from.as_ref(), &to, opts);
    let errors_before = guard::block_contract_errors(project_dir);
    let passed_before = apply && cmd_check_with(project_dir, db).await.is_ok();
    let (blocks, block_conflicts) = upgrade_blocks(project_dir, apply)?;
    section(&mut out, "Blocks", &blocks);
    if !opts.skip_connectors {
        let connectors = upgrade_connectors(project_dir, opts.catalog.as_deref(), apply)
            .unwrap_or_else(|e| format!("  could not upgrade the connectors: {}\n", e.message));
        section(&mut out, "Connectors", &connectors);
    }
    let (files, pending, file_conflicts) = refresh_files(project_dir, &project, apply)?;
    section(&mut out, "Generated files", &files);
    section(&mut out, "Packages", &bump_packages(project_dir, apply)?);
    if !apply {
        out.push_str("Nothing was written (--check).\n");
        return Ok(out);
    }
    // Earlier steps may have changed blok.json (a connector enables its runtime): reload it.
    let mut project = BlokProjectConfig::load(project_dir)?;
    project.blok = Some(CURRENT.to_owned());
    project.save(project_dir)?;
    let _ = writeln!(out, "blok.json now says \"blok\": \"{CURRENT}\".");
    let passed = finish(project_dir, db, pending + block_conflicts, &mut out).await;
    let conflicts = block_conflicts + file_conflicts;
    if conflicts > 0 {
        return Err(upgrade_conflicts(&out, conflicts));
    }
    if passed_before && !passed {
        let breaking = guard::breaking_report(project_dir, &errors_before);
        return Err(broke_check(&out, &breaking));
    }
    Ok(out)
}

fn header(
    project: &BlokProjectConfig,
    from: Option<&Version>,
    to: &Version,
    opts: &UpgradeOptions,
) -> String {
    let shown = from.map_or_else(|| "an unrecorded version".to_owned(), ToString::to_string);
    let mut out = format!("Upgrading {} from BLOK {shown} to {to}", project.name);
    out.push_str(if opts.check {
        " (check only):\n"
    } else {
        ":\n"
    });
    if from == Some(to) {
        return out;
    }
    let notes = render_notes(&notes_between(CHANGELOG, from, to));
    if from.is_none() {
        out.push_str(
            "  blok.json has no \"blok\" version, so only this release's notes are shown; pass \
             --from <version> to see every release since yours.\n",
        );
    }
    if !notes.is_empty() {
        let _ = write!(out, "\nRead before deploying (CHANGELOG.md):\n{notes}");
    }
    out
}

fn section(out: &mut String, title: &str, body: &str) {
    if !body.is_empty() {
        let _ = write!(out, "\n{title}:\n{body}");
    }
}

/// `blokctl check` on the upgraded project, and what is left to do by hand. Returns whether
/// the check passed.
async fn finish(project_dir: &Path, db: Option<&str>, pending: usize, out: &mut String) -> bool {
    let passed = match cmd_check_with(project_dir, db).await {
        Ok(report) => {
            out.push_str("blokctl check: OK.\n");
            for note in report.lines().filter(|l| l.starts_with("Query types:")) {
                let _ = writeln!(out, "{note}");
            }
            true
        }
        Err(e) => {
            let _ = writeln!(out, "blokctl check found what to fix:\n{}", e.message);
            false
        }
    };
    if pending > 0 {
        let _ = writeln!(
            out,
            "{pending} file(s) need you: resolve the <<<<<<< markers, or merge the new versions \
             from .blok/upgrade/ (then delete that folder)."
        );
    }
    passed
}

/// The upgrade broke `blokctl check` on a project it passed (BLOK-208): say which block
/// contracts grew an error and where the app calls them.
fn broke_check(out: &str, breaking: &str) -> BlokError {
    let why = if breaking.is_empty() {
        "blokctl check passed before this upgrade and fails after it (see above).\n".to_owned()
    } else {
        format!(
            "blokctl check passed before this upgrade and fails after it: a block node kept its \
             version but gained errors, which your own workflows do not handle:\n{breaking}"
        )
    };
    fail(
        "upgrade_broke_check",
        format!("{out}\n{why}"),
        ErrorCategory::Configuration,
    )
    .with_remediation(
        "Map the new errors in those workflows (the http trigger's `errors`, or an `onError`), \
         or restore the old block files with git; a node that gains errors in a block upgrade is \
         a BLOK bug (ADR 0033): report it.",
    )
}

/// The `blocks/*.block.json` of a project, in order.
pub(crate) fn block_manifests(project_dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(project_dir.join("blocks")) else {
        return Vec::new();
    };
    let mut manifests: Vec<PathBuf> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.to_string_lossy().ends_with(".block.json"))
        .collect();
    manifests.sort();
    manifests
}

/// What this release would eject for an installed official block, with only the optional
/// features the project already has (ADR 0044); `None` for a block that is not official.
pub(crate) fn release_template(
    manifest: &BlockInstallManifest,
) -> Result<Option<BlockTemplate>, BlokError> {
    let Some(template) = find_builtin_block(&manifest.name) else {
        return Ok(None);
    };
    let features = installed_features(&template.slug, manifest.files.keys());
    with_features(&template, &manifest.adapter, &features).map(Some)
}

/// Every ejected `@blok/*` block whose files differ from this release's (catalog connectors
/// are tracked in `blocks/` too, but upgraded from the catalog), and how many files are left
/// with a conflict. A conflict in one block never stops the others.
fn upgrade_blocks(project_dir: &Path, apply: bool) -> Result<(String, usize), BlokError> {
    let (mut out, mut conflicts) = (String::new(), 0);
    for path in block_manifests(project_dir) {
        let manifest = BlockInstallManifest::load(&path)?;
        let Some(template) = release_template(&manifest)? else {
            continue;
        };
        if block_is_current(project_dir, &manifest, &template)? {
            let _ = writeln!(out, "  {} {}: up to date", manifest.name, manifest.version);
        } else if apply {
            let (report, needs_you) = upgrade_one_block(project_dir, &manifest.name)?;
            conflicts += needs_you;
            for line in report.lines() {
                let _ = writeln!(out, "  {line}");
            }
        } else {
            let _ = writeln!(
                out,
                "  {}: {} -> {} (new files from this release)",
                manifest.name, manifest.version, template.version
            );
        }
    }
    Ok((out, conflicts))
}

/// The agent guides and deploy files, merged with the app's edits. Returns the report, how
/// many files are left for the developer and how many of them hold conflict markers.
fn refresh_files(
    project_dir: &Path,
    project: &BlokProjectConfig,
    apply: bool,
) -> Result<(String, usize, usize), BlokError> {
    let mut files: Vec<(String, String)> = PROJECT_AGENT_DOCS
        .iter()
        .map(|(rel, content)| ((*rel).to_owned(), (*content).to_owned()))
        .collect();
    let settings = DeploySettings::load(project_dir).or_else(|| DeploySettings::infer(project_dir));
    if let Some(settings) = settings {
        files.extend(render_deploy_files(project_dir, project, &settings)?);
    }
    let (mut out, mut pending, mut conflicts) = (String::new(), 0, 0);
    for (rel, content) in files {
        let outcome = refresh(project_dir, &rel, &content, apply)?;
        if outcome == Refresh::Missing {
            continue;
        }
        pending += usize::from(matches!(outcome, Refresh::Conflict | Refresh::Proposed));
        conflicts += usize::from(outcome == Refresh::Conflict);
        let _ = writeln!(out, "  {rel}: {}", outcome.describe());
    }
    Ok((out, pending, conflicts))
}

/// The `@blokjs/*` packages this release's templates pin (`blokctl add spa`), raised in the
/// app's `package.json` files that use them.
fn bump_packages(project_dir: &Path, apply: bool) -> Result<String, BlokError> {
    let template: Value =
        serde_json::from_str(crate::commands::client::PACKAGE_JSON).unwrap_or_default();
    let wanted = blokjs_deps(&template);
    let mut out = String::new();
    for rel in ["package.json", "client/package.json"] {
        let path = project_dir.join(rel);
        let Ok(mut text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let have = blokjs_deps(&serde_json::from_str(&text).unwrap_or_default());
        let mut changed = false;
        for (name, range) in &wanted {
            let Some((_, current)) = have.iter().find(|(n, _)| n == name) else {
                continue;
            };
            if current == range {
                continue;
            }
            if let Some(next) = set_string_value(&text, name, range) {
                text = next;
                changed = true;
                let _ = writeln!(out, "  {rel}: {name} {current} -> {range}");
            }
        }
        if changed && apply {
            std::fs::write(&path, &text)
                .map_err(|e| crate::project::cli_io("write package.json", &e))?;
            let dir = Path::new(rel)
                .parent()
                .filter(|p| !p.as_os_str().is_empty());
            let at = dir.map_or_else(String::new, |d| format!(" in {}", d.display()));
            let _ = writeln!(out, "  run `bun install`{at}");
        }
    }
    Ok(out)
}

fn blokjs_deps(package: &Value) -> Vec<(String, String)> {
    ["dependencies", "devDependencies"]
        .iter()
        .filter_map(|key| package.get(key).and_then(Value::as_object))
        .flatten()
        .filter(|(name, _)| name.starts_with("@blokjs/"))
        .filter_map(|(name, v)| Some((name.clone(), v.as_str()?.to_owned())))
        .collect()
}

/// `text` with the string value of the first `"key": "..."` replaced, keeping the file's layout.
fn set_string_value(text: &str, key: &str, value: &str) -> Option<String> {
    let key_at = text.find(&format!("\"{key}\""))? + key.len() + 2;
    let colon = key_at + text[key_at..].find(':')?;
    let open = colon + text[colon..].find('"')?;
    let close = open + 1 + text[open + 1..].find('"')?;
    Some(format!(
        "{}\"{value}\"{}",
        &text[..open],
        &text[close + 1..]
    ))
}

mod guard;
#[cfg(test)]
mod tests;
