use std::collections::BTreeSet;
use std::path::PathBuf;

use blok_registry::{add_block, builtin_block_catalog, released_block_errors, with_features};

use super::*;

const LIB: &str = "nodes/v1/auth/lib/lib.mjs";

fn v(raw: &str) -> Version {
    Version::parse(raw).unwrap()
}

fn newest_auth() -> String {
    find_builtin_block("@blok/auth").unwrap().version
}

/// A project with `@blok/auth` as `version` ejected it: an older one has another `lib.mjs`.
fn project(label: &str, version: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-fixes-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let auth = find_builtin_block("@blok/auth").unwrap();
    let mut auth = with_features(&auth, "sql", &[]).unwrap();
    if version != auth.version {
        version.clone_into(&mut auth.version);
        let lib = auth.files.iter_mut().find(|f| f.relative_path == LIB);
        lib.unwrap().content.push_str("// as it was\n");
    }
    add_block(&dir, &auth, "sql", false).unwrap();
    dir
}

fn append(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    let now = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("{now}{text}")).unwrap();
}

#[test]
fn a_block_behind_a_fix_names_the_fix_and_the_command() {
    let dir = project("behind", "3.7.0");
    let said = pending(&dir);
    assert!(
        said.starts_with("Warning: @blok/auth 3.7.0 lacks 1 security fix(es):\n"),
        "{said}"
    );
    assert!(said.contains("  - fixed in 3.7.1: Access from before"));
    assert!(said.contains("(BLOK-755)") && !said.contains("BLOK-753"));
    assert!(said.ends_with("  Run `blokctl upgrade`, then deploy.\n"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_block_behind_a_fix_with_changed_files_says_it_is_not_sure() {
    let dir = project("behind-edited", "3.6.0");
    append(&dir, LIB, "// ours\n");
    let said = pending(&dir);
    assert!(said.contains("BLOK-753") && said.contains("BLOK-755"));
    assert!(said.contains("cannot be sure"), "{said}");
    assert!(said.contains(&format!("Look at {LIB}.\n")), "{said}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_block_with_every_fix_is_silent_also_when_the_app_changed_it() {
    let dir = project("current", &newest_auth());
    assert_eq!(pending(&dir), "");
    append(&dir, LIB, "// ours\n");
    std::fs::remove_file(dir.join("workflows/v1/auth/me/me.json")).unwrap();
    assert_eq!(pending(&dir), "");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_old_version_whose_files_are_this_releases_is_silent() {
    let dir = project("same-files", &newest_auth());
    let path = dir.join("blocks/auth.block.json");
    let mut manifest = BlockInstallManifest::load(&path).unwrap();
    "3.6.0".clone_into(&mut manifest.version);
    manifest.save(&path).unwrap();
    assert_eq!(pending(&dir), "", "`blokctl upgrade` has nothing to write");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_upgrade_left_with_conflicts_shows_until_they_are_resolved() {
    let dir = project("conflict", &newest_auth());
    let me = "workflows/v1/auth/me/me.json";
    let ours = std::fs::read_to_string(dir.join(LIB)).unwrap();
    append(
        &dir,
        LIB,
        "<<<<<<< yours\na\n=======\nb\n>>>>>>> upstream\n",
    );
    std::fs::remove_file(dir.join(me)).unwrap();
    let proposal = dir.join(UPGRADE_PROPOSAL_DIR).join(me);
    std::fs::create_dir_all(proposal.parent().unwrap()).unwrap();
    std::fs::write(&proposal, "{}").unwrap();
    let said = pending(&dir);
    assert!(said.contains("is not finished"), "{said}");
    assert!(said.contains(&format!("{LIB}: resolve")), "{said}");
    assert!(
        said.contains(&format!("merge .blok/upgrade/{me}")),
        "{said}"
    );

    std::fs::write(dir.join(LIB), format!("{ours}// both\n")).unwrap();
    std::fs::remove_file(&proposal).unwrap();
    assert_eq!(pending(&dir), "");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_manifest_doctor_cannot_read_is_not_silent_and_a_connector_is_not_a_block() {
    let dir = project("unreadable", "3.7.0");
    let path = dir.join("blocks/auth.block.json");
    let mut manifest = BlockInstallManifest::load(&path).unwrap();
    "newest".clone_into(&mut manifest.version);
    manifest.save(&path).unwrap();
    assert!(pending(&dir).contains("\"newest\" is not a version"));
    std::fs::write(&path, "<<<<<<< HEAD\n").unwrap();
    assert!(pending(&dir).contains("cannot tell whether this block"));
    "auth".clone_into(&mut manifest.name);
    "0.1.0".clone_into(&mut manifest.version);
    manifest.save(&path).unwrap();
    assert_eq!(pending(&dir), "");
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(pending(&dir), "", "no blocks/ at all");
}

/// The official blocks a changelog item names: `@blok/auth`, or a node of one (`webhooks/deliver@1`).
fn blocks_named(item: &str) -> BTreeSet<String> {
    let nodes = released_block_errors();
    builtin_block_catalog()
        .into_iter()
        .filter(|block| {
            let mut words = item.split(|c: char| !(c.is_ascii_alphanumeric() || "@/-".contains(c)));
            let prefix = format!("{}/", block.slug);
            words.any(|w| w == block.name || (w.starts_with(&prefix) && nodes.contains_key(w)))
        })
        .map(|block| block.name)
        .collect()
}

#[test]
fn every_security_item_that_names_a_block_is_in_the_list() {
    for item in security_items(CHANGELOG) {
        for block in blocks_named(&item) {
            assert!(
                SECURITY_FIXES
                    .iter()
                    .any(|fix| fix.block == block && item.contains(fix.note)),
                "CHANGELOG.md has a security item about {block} that `blokctl doctor` does not know. \
                 Add it to SECURITY_FIXES (commands/security_fixes.rs), with the first version of \
                 the block that has the fix:\n{item}"
            );
        }
    }
}

#[test]
fn every_fix_in_the_list_is_one_changelog_item_and_a_version_an_app_can_get() {
    let items = security_items(CHANGELOG);
    for fix in SECURITY_FIXES {
        let found = items.iter().filter(|item| item.contains(fix.note)).count();
        assert_eq!(found, 1, "{} {}: {}", fix.block, fix.fixed, fix.note);
        let newest = find_builtin_block(fix.block).unwrap().version;
        assert!(v(fix.fixed) <= v(&newest), "{} {}", fix.block, fix.fixed);
    }
}

#[test]
fn a_node_id_names_its_block_and_unreleased_items_count() {
    let named =
        blocks_named("**`webhooks/deliver@1` sends to `@blok/auth`, not `http/request@1`.**");
    assert_eq!(
        named.into_iter().collect::<Vec<_>>(),
        ["@blok/auth", "@blok/webhooks"]
    );
    let log = "## [Unreleased]\n\n### Security\n\n- **New.** Text\n  more.\n\n### Fixed\n\n- no\n\n\
               ## [3.0.0-beta.1] — d\n\n### Security\n\n- Old.\n";
    assert_eq!(security_items(log), ["**New.** Text more.", "Old."]);
}
