//! Layer 2 Marketplace: ejectable modular blocks (`add`, `upgrade` 3-way merge, `remove`).
//!
//! Blocks eject clean, editable JSON workflows and node contracts directly into the user's
//! repository, tracking original file digests in `blocks/<slug>.block.json` and base snapshots
//! in `.blok/blocks-base/<slug>/` so upgrades never clobber user customizations.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory};

use crate::integrity::compute_digest;
use crate::layer1::{safe_rel_path, validate_path_segment};
use crate::lockfile::{BlockInstallManifest, io_err};
use crate::merge::merge_three_way;

/// Single file emitted by an ejectable modular block template.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockFile {
    pub relative_path: String,
    pub content: String,
}

/// Definition of a Laravel/shadcn-style ejectable block (`@blok/auth`, `@blok/billing`, etc.).
#[derive(Debug, Clone)]
pub struct BlockTemplate {
    pub name: String,
    pub slug: String,
    pub version: String,
    pub description: String,
    pub supported_adapters: Vec<String>,
    /// Runtimes able to execute the block's handlers; the project needs at least one of them.
    pub required_runtimes: Vec<String>,
    pub files: Vec<BlockFile>,
    /// Per adapter, files that replace the entry of `files` with the same path; an empty one
    /// leaves that file out (the `memory` adapter ejects no migration: it keeps its own files).
    pub adapter_files: BTreeMap<String, Vec<BlockFile>>,
    /// Per optional feature, files that replace the entry of `files` with the same path, or join
    /// it when they belong to a part the project has (`block_features::with_features`).
    pub feature_files: BTreeMap<String, Vec<BlockFile>>,
}

impl BlockTemplate {
    /// The files ejected with `adapter` (`{{ADAPTER}}` not yet rendered).
    pub fn files_for(&self, adapter: &str) -> Vec<BlockFile> {
        let overrides = self
            .adapter_files
            .get(adapter)
            .map_or(&[][..], Vec::as_slice);
        self.files
            .iter()
            .map(|file| {
                overrides
                    .iter()
                    .find(|o| o.relative_path == file.relative_path)
                    .unwrap_or(file)
            })
            .filter(|file| !file.content.is_empty())
            .cloned()
            .collect()
    }
}

/// Summary returned by `add_block`.
#[derive(Debug, Clone)]
pub struct AddBlockReport {
    pub manifest: BlockInstallManifest,
    pub manifest_path: PathBuf,
    pub written_files: Vec<String>,
}

/// Summary returned by `upgrade_block`.
#[derive(Debug, Clone)]
pub struct UpgradeBlockReport {
    pub from_version: String,
    pub to_version: String,
    pub updated_clean: Vec<String>,
    pub merged_auto: Vec<String>,
    pub conflicts: Vec<String>,
    pub added: Vec<String>,
    /// Files the app deleted or moved that this release changed: their new version is in
    /// `.blok/upgrade/<path>`, to merge by hand.
    pub gone: Vec<String>,
}

impl UpgradeBlockReport {
    /// The upgrade of `name` in a few lines: counts, then each file the developer must look at.
    pub fn summary(&self, name: &str) -> String {
        let mut out = format!(
            "Upgraded {name} ({} -> {}): {} clean, {} merged, {} conflict(s), {} added.\n",
            self.from_version,
            self.to_version,
            self.updated_clean.len(),
            self.merged_auto.len(),
            self.conflicts.len() + self.gone.len(),
            self.added.len()
        );
        for file in &self.conflicts {
            let _ = writeln!(out, "  CONFLICT {file}: resolve the <<<<<<< markers");
        }
        for file in &self.gone {
            let _ = writeln!(
                out,
                "  CONFLICT {file}: deleted or moved by you, changed in this release; its new \
                 version is in {UPGRADE_PROPOSAL_DIR}/{file}"
            );
        }
        out
    }

    /// Files left for the developer: conflict markers, or a new version of a file they removed.
    pub fn needs_you(&self) -> usize {
        self.conflicts.len() + self.gone.len()
    }
}

/// Summary returned by `remove_block`.
#[derive(Debug, Clone)]
pub struct RemoveBlockReport {
    pub removed_files: Vec<String>,
    pub kept_modified: Vec<String>,
}

/// Ejects a modular block into `project_dir`, recording digests in `blocks/<slug>.block.json`.
pub fn add_block(
    project_dir: &Path,
    template: &BlockTemplate,
    adapter: &str,
    force: bool,
) -> Result<AddBlockReport, BlokError> {
    if !template.supported_adapters.iter().any(|a| a == adapter) {
        return Err(BlokError::invalid_input(
            format!(
                "Adapter \"{adapter}\" is not supported by {}. Supported adapters: {}.",
                template.name,
                template.supported_adapters.join(", ")
            ),
            "registry.layer2",
        ));
    }

    let slug = validate_path_segment(&template.slug, "registry.layer2")?;
    let files = place_migrations(project_dir, template.files_for(adapter))?;
    if !force {
        refuse_overwrites(project_dir, slug, &template.name, (&files, adapter))?;
    }

    let mut digests = BTreeMap::new();
    let mut written = Vec::with_capacity(files.len());
    let base_root = project_dir.join(".blok/blocks-base").join(slug);

    for file in &files {
        let rel = safe_rel_path(&file.relative_path, "registry.layer2")?;
        let rendered = file.content.replace("{{ADAPTER}}", adapter);
        let dest = project_dir.join(&rel);
        write_with_parents(&dest, &rendered)?;

        let base_dest = base_root.join(&rel);
        write_with_parents(&base_dest, &rendered)?;

        digests.insert(
            file.relative_path.clone(),
            crate::integrity::compute_digest(rendered.as_bytes()),
        );
        written.push(file.relative_path.clone());
    }

    let manifest = BlockInstallManifest {
        name: template.name.clone(),
        slug: template.slug.clone(),
        version: template.version.clone(),
        adapter: adapter.to_owned(),
        files: digests,
    };
    let manifest_path = project_dir
        .join("blocks")
        .join(format!("{}.block.json", template.slug));
    manifest.save(&manifest_path)?;

    Ok(AddBlockReport {
        manifest,
        manifest_path,
        written_files: written,
    })
}

/// Fails with `block_file_exists` when adding `files` would replace one the project has. A file
/// another block installed (the helpers of a connector's nodes) is shared as it is.
fn refuse_overwrites(
    project_dir: &Path,
    slug: &str,
    name: &str,
    (files, adapter): (&[BlockFile], &str),
) -> Result<(), BlokError> {
    let shared = files_of_others(project_dir, slug);
    for file in files {
        let rel = safe_rel_path(&file.relative_path, "registry.layer2")?;
        let dest = project_dir.join(&rel);
        let rendered = file.content.replace("{{ADAPTER}}", adapter);
        let same = || {
            shared.contains(&file.relative_path)
                && std::fs::read(&dest).is_ok_and(|now| now == rendered.as_bytes())
        };
        if dest.exists() && !same() {
            return Err(BlokError::new(
                "block_file_exists",
                format!(
                    "Refusing to overwrite existing file \"{}\" while adding {name}. Pass --force to overwrite.",
                    file.relative_path
                ),
                "registry.layer2",
                ErrorCategory::Conflict,
            ));
        }
    }
    Ok(())
}

/// Where `upgrade_block` writes the new version of a file the app deleted or moved.
pub const UPGRADE_PROPOSAL_DIR: &str = ".blok/upgrade";

/// What upgrading one file of a block did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FileUpgrade {
    Clean,
    Merged,
    Conflict,
    Added,
    /// Deleted or moved by the app, changed by the release: written under `.blok/upgrade/`.
    Gone,
    /// Deleted or moved by the app, unchanged by the release: left deleted.
    KeptDeleted,
}

/// Upgrades an already-ejected modular block using 3-way merge so user edits are preserved.
///
/// A file the app edited is merged with the new version (different edits to the same lines
/// are left between conflict markers); one the app deleted or moved is never brought back:
/// when the release changed it, its new version goes to `.blok/upgrade/<path>` and it is
/// reported as a conflict. Without the copy kept at eject time, an edited file conflicts as a
/// whole rather than being overwritten.
pub fn upgrade_block(
    project_dir: &Path,
    slug: &str,
    new_template: &BlockTemplate,
) -> Result<UpgradeBlockReport, BlokError> {
    let slug = validate_path_segment(slug, "registry.layer2")?;
    let manifest_path = project_dir
        .join("blocks")
        .join(format!("{slug}.block.json"));
    let mut manifest = BlockInstallManifest::load(&manifest_path)?;
    let mut report = UpgradeBlockReport {
        from_version: manifest.version.clone(),
        to_version: new_template.version.clone(),
        updated_clean: Vec::new(),
        merged_auto: Vec::new(),
        conflicts: Vec::new(),
        added: Vec::new(),
        gone: Vec::new(),
    };
    let base_root = project_dir.join(".blok/blocks-base").join(slug);
    for file in &place_migrations(project_dir, new_template.files_for(&manifest.adapter))? {
        let upstream = file.content.replace("{{ADAPTER}}", &manifest.adapter);
        let rel = &file.relative_path;
        // An ejected migration may already be applied: it is never edited (ADR 0029, 0044).
        if is_migration(rel)
            && project_dir
                .join(safe_rel_path(rel, "registry.layer2")?)
                .exists()
        {
            continue;
        }
        let outcome = upgrade_file(project_dir, &base_root, &manifest, rel, &upstream)?;
        manifest
            .files
            .insert(rel.clone(), compute_digest(upstream.as_bytes()));
        let list = match outcome {
            FileUpgrade::Clean => &mut report.updated_clean,
            FileUpgrade::Merged => &mut report.merged_auto,
            FileUpgrade::Conflict => &mut report.conflicts,
            FileUpgrade::Added => &mut report.added,
            FileUpgrade::Gone => &mut report.gone,
            FileUpgrade::KeptDeleted => continue,
        };
        list.push(rel.clone());
    }
    manifest.version.clone_from(&new_template.version);
    manifest.save(&manifest_path)?;
    Ok(report)
}

/// Brings one file of a block to `upstream`, then keeps `upstream` as its base.
fn upgrade_file(
    project_dir: &Path,
    base_root: &Path,
    manifest: &BlockInstallManifest,
    rel: &str,
    upstream: &str,
) -> Result<FileUpgrade, BlokError> {
    let safe = safe_rel_path(rel, "registry.layer2")?;
    let dest = project_dir.join(&safe);
    let base_dest = base_root.join(&safe);
    let base = std::fs::read_to_string(&base_dest).ok();
    let outcome = if dest.exists() {
        let ours =
            std::fs::read_to_string(&dest).map_err(|e| io_err("read user block file", &e))?;
        if manifest.files.get(rel) == Some(&compute_digest(ours.as_bytes())) {
            write_with_parents(&dest, upstream)?;
            FileUpgrade::Clean
        } else {
            // No base copy: nothing says which lines are the app's, so all of them are.
            let merged = merge_three_way(base.as_deref().unwrap_or_default(), &ours, upstream);
            write_with_parents(&dest, &merged.content)?;
            if merged.had_conflicts {
                FileUpgrade::Conflict
            } else {
                FileUpgrade::Merged
            }
        }
    } else if !manifest.files.contains_key(rel) {
        write_with_parents(&dest, upstream)?;
        FileUpgrade::Added
    } else if base.as_deref() == Some(upstream) {
        FileUpgrade::KeptDeleted
    } else {
        let proposal = project_dir.join(UPGRADE_PROPOSAL_DIR).join(&safe);
        write_with_parents(&proposal, upstream)?;
        FileUpgrade::Gone
    };
    write_with_parents(&base_dest, upstream)?;
    Ok(outcome)
}

/// Safely removes an ejected modular block, protecting user-modified files unless `force == true`.
pub fn remove_block(
    project_dir: &Path,
    slug: &str,
    force: bool,
) -> Result<RemoveBlockReport, BlokError> {
    let slug = validate_path_segment(slug, "registry.layer2")?;
    let manifest_path = project_dir
        .join("blocks")
        .join(format!("{slug}.block.json"));
    let manifest = BlockInstallManifest::load(&manifest_path)?;

    let mut removed_files = Vec::new();
    let mut kept_modified = Vec::new();
    let shared = files_of_others(project_dir, slug);

    for (rel, original_digest) in &manifest.files {
        // The block's tables stay: its migrations are part of the project's history (ADR 0044).
        if is_migration(rel) || shared.contains(rel) {
            continue;
        }
        let safe_rel = safe_rel_path(rel, "registry.layer2")?;
        let dest = project_dir.join(&safe_rel);
        if !dest.exists() {
            continue;
        }
        let bytes = std::fs::read(&dest).map_err(|e| io_err("read block file", &e))?;
        let is_modified = crate::integrity::compute_digest(&bytes) != *original_digest;
        if is_modified && !force {
            kept_modified.push(rel.clone());
            continue;
        }
        std::fs::remove_file(&dest).map_err(|e| io_err("remove block file", &e))?;
        removed_files.push(rel.clone());
    }

    if kept_modified.is_empty() || force {
        let _ = std::fs::remove_file(&manifest_path);
        let _ = std::fs::remove_dir_all(project_dir.join(".blok/blocks-base").join(slug));
    }

    Ok(RemoveBlockReport {
        removed_files,
        kept_modified,
    })
}

/// The files the project's other blocks installed too, which outlive this one.
fn files_of_others(project_dir: &Path, slug: &str) -> BTreeSet<String> {
    let Ok(entries) = std::fs::read_dir(project_dir.join("blocks")) else {
        return BTreeSet::new();
    };
    entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.to_string_lossy().ends_with(".block.json"))
        .filter_map(|path| BlockInstallManifest::load(&path).ok())
        .filter(|other| other.slug != slug)
        .flat_map(|other| other.files.into_keys())
        .collect()
}

/// Whether an ejected block already holds `template`'s files: each one `upgrade_block` would
/// write (migrations at their project number; one already in the project is never rewritten)
/// is the one the project last took in.
pub fn block_is_current(
    project_dir: &Path,
    manifest: &BlockInstallManifest,
    template: &BlockTemplate,
) -> Result<bool, BlokError> {
    for file in place_migrations(project_dir, template.files_for(&manifest.adapter))? {
        let rel = &file.relative_path;
        if is_migration(rel)
            && project_dir
                .join(safe_rel_path(rel, "registry.layer2")?)
                .exists()
        {
            continue;
        }
        let rendered = file.content.replace("{{ADAPTER}}", &manifest.adapter);
        if manifest.files.get(rel) != Some(&compute_digest(rendered.as_bytes())) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether a block file is one of the project's migrations (`migrations/NNNN_name.sql`).
fn is_migration(relative_path: &str) -> bool {
    relative_path.starts_with("migrations/")
}

/// The number of a project migration file name (`0007_blok_auth.sql` is 7 and `blok_auth`).
fn numbered(file_name: &str) -> Option<(u32, &str)> {
    let (number, rest) = file_name.split_once('_')?;
    let name = rest.strip_suffix(".sql")?;
    let all_digits = !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit());
    all_digits.then(|| number.parse().ok().map(|n| (n, name)))?
}

/// A block ships its tables as unnumbered `migrations/<name>.sql` (ADR 0044). Each takes the number
/// it already has in the project (`migrations/0007_<name>.sql`, from an earlier add or upgrade), or
/// else the next free one, in the block's order, so it runs after the app's own migrations.
fn place_migrations(
    project_dir: &Path,
    files: Vec<BlockFile>,
) -> Result<Vec<BlockFile>, BlokError> {
    let mut existing = BTreeMap::new();
    let mut next = 1;
    if let Ok(entries) = std::fs::read_dir(project_dir.join("migrations")) {
        for entry in entries {
            let file_name = entry
                .map_err(|e| io_err("read migrations/", &e))?
                .file_name();
            if let Some((number, name)) = numbered(&file_name.to_string_lossy()) {
                next = next.max(number + 1);
                existing.insert(name.to_owned(), number);
            }
        }
    }
    let mut placed = Vec::with_capacity(files.len());
    for mut file in files {
        let unnumbered = file
            .relative_path
            .strip_prefix("migrations/")
            .and_then(|rest| rest.strip_suffix(".sql"))
            .filter(|name| !name.contains('/') && numbered(&format!("{name}.sql")).is_none())
            .map(str::to_owned);
        if let Some(name) = unnumbered {
            let number = *existing.entry(name.clone()).or_insert_with(|| {
                next += 1;
                next - 1
            });
            file.relative_path = format!("migrations/{number:04}_{name}.sql");
        }
        placed.push(file);
    }
    Ok(placed)
}

fn write_with_parents(path: &Path, content: &str) -> Result<(), BlokError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io_err("mkdir parent", &e))?;
    }
    std::fs::write(path, content).map_err(|e| io_err("write block file", &e))
}
