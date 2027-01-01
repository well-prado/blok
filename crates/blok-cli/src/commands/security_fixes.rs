//! What `blokctl doctor` says about security fixes an installed official block lacks (BLOK-756).
//!
//! The list is compiled into `blokctl`, like the changelog its words come from: `doctor` asks no
//! server, and knows the fixes released up to its own version.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;
use blok_registry::{
    BlockInstallManifest, UPGRADE_PROPOSAL_DIR, block_is_current, compute_digest,
    find_builtin_block, has_conflict_markers, safe_rel_path,
};

use crate::commands::release_notes::{CHANGELOG, Version, headline, security_items};
use crate::commands::upgrade::{block_manifests, release_template};

/// A security fix in an official block. An item of the changelog's `Security` section that names
/// an official block, or one of its nodes, needs one of these per block: a test checks it.
struct SecurityFix {
    block: &'static str,
    /// The first released version of the block that has the fix.
    fixed: &'static str,
    /// Words found in that changelog item and in no other: its issue, else a part of its headline.
    note: &'static str,
}

const fn fix(block: &'static str, fixed: &'static str, note: &'static str) -> SecurityFix {
    SecurityFix { block, fixed, note }
}

const OPEN_ROUTES: &str = "Ejected blocks no longer act for anyone who calls them.";
const OWN_NETWORK: &str = "webhook deliveries no longer reach the server's own network.";
const MAPPED_IPV6: &str = "refuse IPv4-mapped IPv6 URLs.";

/// Each block's fixes, oldest first.
const SECURITY_FIXES: &[SecurityFix] = &[
    fix("@blok/auth", "2.4.0", OPEN_ROUTES),
    fix("@blok/auth", "3.4.1", "BLOK-236"),
    fix("@blok/auth", "3.6.0", "BLOK-688"),
    fix("@blok/auth", "3.6.0", "BLOK-689"),
    fix("@blok/auth", "3.6.1", "BLOK-753"),
    fix("@blok/auth", "3.7.1", "BLOK-755"),
    fix("@blok/billing", "2.2.0", OPEN_ROUTES),
    fix("@blok/mail", "1.1.0", OPEN_ROUTES),
    fix("@blok/notifications", "2.3.0", OPEN_ROUTES),
    fix("@blok/notifications", "2.3.0", OWN_NETWORK),
    fix("@blok/notifications", "4.0.0", MAPPED_IPV6),
    fix("@blok/notifications", "4.0.2", "BLOK-616"),
    // Fixed in 3.0.0-beta.6, which left the block at 2.1.0: 2.2.0 is the first version sure to have it.
    fix("@blok/queue", "2.2.0", "takes an admin token and an"),
    fix("@blok/storage", "1.1.0", OPEN_ROUTES),
    fix("@blok/webhooks", "2.3.0", OPEN_ROUTES),
    fix("@blok/webhooks", "2.3.0", OWN_NETWORK),
    fix("@blok/webhooks", "3.0.0", MAPPED_IPV6),
    fix("@blok/webhooks", "3.1.2", "BLOK-616"),
];

/// How many of a block's changed files a warning names.
const FILES_SHOWN: usize = 5;

/// The warnings for every official block of the project, empty when there is nothing to do.
pub(crate) fn pending(project_dir: &Path) -> String {
    let mut out = String::new();
    for path in block_manifests(project_dir) {
        match BlockInstallManifest::load(&path) {
            Ok(manifest) => {
                // A catalog connector is tracked in `blocks/` too, under a name of its own.
                if find_builtin_block(&manifest.name).is_some_and(|b| b.name == manifest.name) {
                    out.push_str(&lacking(project_dir, &manifest));
                    out.push_str(&unfinished_upgrade(project_dir, &manifest));
                }
            }
            Err(err) => {
                let _ = writeln!(
                    out,
                    "Warning: doctor cannot tell whether this block lacks a security fix. {}",
                    err.message
                );
            }
        }
    }
    out
}

/// `found` with the warnings after it: a doctor that fails for another reason shows them too.
pub(crate) fn add_to(
    found: Result<String, BlokError>,
    warnings: &str,
) -> Result<String, BlokError> {
    match found {
        Ok(report) => Ok(format!("{report}{warnings}")),
        Err(mut err) => {
            if !warnings.is_empty() {
                err.message = format!("{}\n{}", err.message.trim_end(), warnings.trim_end());
            }
            Err(err)
        }
    }
}

/// The fixes a block's version lacks.
fn lacking(project_dir: &Path, manifest: &BlockInstallManifest) -> String {
    let Some(installed) = Version::parse(&manifest.version) else {
        return format!(
            "Warning: doctor cannot tell whether {} lacks a security fix: \"{}\" is not a version.\n",
            manifest.name, manifest.version
        );
    };
    let missing: Vec<&SecurityFix> = SECURITY_FIXES
        .iter()
        .filter(|fix| fix.block == manifest.name)
        .filter(|fix| Version::parse(fix.fixed).is_some_and(|fixed| installed < fixed))
        .collect();
    if missing.is_empty() || took_this_release(project_dir, manifest) {
        return String::new();
    }
    let mut out = format!(
        "Warning: {} {} lacks {} security fix(es):\n",
        manifest.name,
        manifest.version,
        missing.len()
    );
    let items = security_items(CHANGELOG);
    for fix in missing {
        let item = items.iter().find(|item| item.contains(fix.note));
        let what = item.map_or_else(|| fix.note.to_owned(), |item| headline(item));
        let _ = writeln!(out, "  - fixed in {}: {what}", fix.fixed);
    }
    out.push_str(&what_to_do(&changed_files(project_dir, manifest)));
    out
}

/// Whether the project took this release's files already. An upgrade that finds nothing to write
/// leaves the old version in the manifest, so the version alone would warn for ever.
fn took_this_release(project_dir: &Path, manifest: &BlockInstallManifest) -> bool {
    let Ok(Some(template)) = release_template(manifest) else {
        return false;
    };
    block_is_current(project_dir, manifest, &template).unwrap_or(false)
}

fn what_to_do(changed: &[&str]) -> String {
    if changed.is_empty() {
        return "  Run `blokctl upgrade`, then deploy.\n".to_owned();
    }
    let mut files = changed[..changed.len().min(FILES_SHOWN)].join(", ");
    if changed.len() > FILES_SHOWN {
        let _ = write!(files, " and {} more", changed.len() - FILES_SHOWN);
    }
    format!(
        "  You changed or removed files of this block, so doctor cannot be sure: a fix you made by \
         hand does not show in its version. Look at {files}.\n  Run `blokctl upgrade`, which keeps \
         your changes, resolve each CONFLICT it lists, then deploy.\n"
    )
}

/// The block's files that are no longer as BLOK wrote them.
fn changed_files<'a>(project_dir: &Path, manifest: &'a BlockInstallManifest) -> Vec<&'a str> {
    let as_written = |rel: &str| safe_rel_path(rel, "cli.doctor").map(|p| project_dir.join(p));
    manifest
        .files
        .iter()
        .filter(|(rel, digest)| {
            let now = as_written(rel).ok().and_then(|p| std::fs::read(p).ok());
            now.is_none_or(|bytes| compute_digest(&bytes) != **digest)
        })
        .map(|(rel, _)| rel.as_str())
        .collect()
}

/// The files an upgrade left for the developer. The manifest has the new version by then, though
/// what the release changed in those files is not in the app.
fn unfinished_upgrade(project_dir: &Path, manifest: &BlockInstallManifest) -> String {
    let mut files = String::new();
    for rel in manifest.files.keys() {
        let Ok(safe) = safe_rel_path(rel, "cli.doctor") else {
            continue;
        };
        let text = std::fs::read_to_string(project_dir.join(&safe));
        if text.is_ok_and(|text| has_conflict_markers(&text)) {
            let _ = writeln!(files, "  - {rel}: resolve the <<<<<<< markers");
        }
        if project_dir.join(UPGRADE_PROPOSAL_DIR).join(&safe).is_file() {
            let _ = writeln!(
                files,
                "  - {rel}: you deleted or moved it; merge {UPGRADE_PROPOSAL_DIR}/{rel} where its \
                 code is now, then delete that copy"
            );
        }
    }
    if files.is_empty() {
        return files;
    }
    format!(
        "Warning: the upgrade of {} to {} is not finished, so a security fix may be missing:\n{files}",
        manifest.name, manifest.version
    )
}

#[cfg(test)]
#[path = "security_fixes_tests.rs"]
mod tests;
