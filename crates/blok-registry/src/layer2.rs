//! Layer 2 Marketplace: ejectable modular blocks (`add`, `upgrade` 3-way merge, `remove`).
//!
//! Blocks eject clean, editable JSON workflows and node contracts directly into the user's
//! repository, tracking original file digests in `blocks/<slug>.block.json` and base snapshots
//! in `.blok/blocks-base/<slug>/` so upgrades never clobber user customizations.

use std::collections::BTreeMap;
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
    /// Per adapter, files that replace the entry of `files` with the same path.
    pub adapter_files: BTreeMap<String, Vec<BlockFile>>,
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
                    .clone()
            })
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
    let files = template.files_for(adapter);
    if !force {
        for file in &files {
            let rel = safe_rel_path(&file.relative_path, "registry.layer2")?;
            let dest = project_dir.join(&rel);
            if dest.exists() {
                return Err(BlokError::new(
                    "block_file_exists",
                    format!(
                        "Refusing to overwrite existing file \"{}\" while adding {}. Pass --force to overwrite.",
                        file.relative_path, template.name
                    ),
                    "registry.layer2",
                    ErrorCategory::Conflict,
                ));
            }
        }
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

/// Upgrades an already-ejected modular block using 3-way merge so user edits are preserved.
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
    let from_version = manifest.version.clone();
    let adapter = manifest.adapter.clone();
    let base_root = project_dir.join(".blok/blocks-base").join(slug);

    let mut updated_clean = Vec::new();
    let mut merged_auto = Vec::new();
    let mut conflicts = Vec::new();
    let mut added = Vec::new();

    for file in &new_template.files_for(&adapter) {
        let rel = safe_rel_path(&file.relative_path, "registry.layer2")?;
        let upstream = file.content.replace("{{ADAPTER}}", &adapter);
        let dest = project_dir.join(&rel);
        let base_dest = base_root.join(&rel);

        if !dest.exists() {
            write_with_parents(&dest, &upstream)?;
            write_with_parents(&base_dest, &upstream)?;
            manifest.files.insert(
                file.relative_path.clone(),
                compute_digest(upstream.as_bytes()),
            );
            added.push(file.relative_path.clone());
            continue;
        }

        let ours =
            std::fs::read_to_string(&dest).map_err(|e| io_err("read user block file", &e))?;
        let current_digest = compute_digest(ours.as_bytes());
        let expected_base_digest = manifest.files.get(&file.relative_path);

        if expected_base_digest == Some(&current_digest) {
            write_with_parents(&dest, &upstream)?;
            updated_clean.push(file.relative_path.clone());
        } else {
            let base = std::fs::read_to_string(&base_dest).unwrap_or_else(|_| ours.clone());
            let outcome = merge_three_way(&base, &ours, &upstream);
            write_with_parents(&dest, &outcome.content)?;
            if outcome.had_conflicts {
                conflicts.push(file.relative_path.clone());
            } else {
                merged_auto.push(file.relative_path.clone());
            }
        }
        write_with_parents(&base_dest, &upstream)?;
        manifest.files.insert(
            file.relative_path.clone(),
            compute_digest(upstream.as_bytes()),
        );
    }

    manifest.version.clone_from(&new_template.version);
    manifest.save(&manifest_path)?;

    Ok(UpgradeBlockReport {
        from_version,
        to_version: new_template.version.clone(),
        updated_clean,
        merged_auto,
        conflicts,
        added,
    })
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

    for (rel, original_digest) in &manifest.files {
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

fn write_with_parents(path: &Path, content: &str) -> Result<(), BlokError> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| io_err("mkdir parent", &e))?;
    }
    std::fs::write(path, content).map_err(|e| io_err("write block file", &e))
}
