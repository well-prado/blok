//! End-to-end tests for `blok-registry`:
//! 1. Layer 1 SRI SHA-256 verification, tampering rejection, provenance gate, and `blok.lock`.
//! 2. Layer 2 modular block eject (`@blok/auth`), clean 3-way merge upgrade, conflict markers, and safe removal.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::path::PathBuf;

use blok_domain::Sha256Digest;
use blok_registry::{
    BlockFile, BuiltinCatalogFetcher, PackageArtifact, PackageFetcher, PackageRef, add_block,
    find_builtin_block, install_package, installed_features, merge_three_way, remove_block,
    upgrade_block, verify_lockfile_integrity, with_features,
};

fn fresh_temp_dir(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-reg-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

struct TamperedFetcher;

impl PackageFetcher for TamperedFetcher {
    fn fetch(&self, pkg: &PackageRef) -> Result<PackageArtifact, blok_domain::BlokError> {
        let mut art = BuiltinCatalogFetcher.fetch(pkg)?;
        art.integrity = Sha256Digest::parse(
            "sha256:0000000000000000000000000000000000000000000000000000000000000000",
        )
        .unwrap();
        Ok(art)
    }
}

#[test]
fn layer1_install_enforces_sri_provenance_and_verifies_blok_lock() {
    let dir = fresh_temp_dir("layer1");
    let pkg = PackageRef::parse("@blok/stripe@1.0.0").unwrap();

    // 1. Tampered digest fails closed BEFORE writing anything to disk
    let err = install_package(&dir, &pkg, &TamperedFetcher, true).unwrap_err();
    assert_eq!(err.code, "registry_integrity_mismatch");
    assert!(!dir.join("blok.lock").exists());

    // 2. Valid package installs with SRI + Sigstore provenance and passes lockfile integrity check
    let report = install_package(&dir, &pkg, &BuiltinCatalogFetcher, true).unwrap();
    assert_eq!(report.locked.name, "@blok/stripe");
    assert_eq!(report.locked.runtime, "runtime.wasi");
    assert!(dir.join(&report.locked.artifact_path).exists());
    assert_eq!(verify_lockfile_integrity(&dir).unwrap().len(), 0);

    // 3. Post-install tampering on disk is caught by verify_lockfile_integrity
    std::fs::write(dir.join(&report.locked.artifact_path), b"corrupted").unwrap();
    let problems = verify_lockfile_integrity(&dir).unwrap();
    assert_eq!(problems.len(), 1);
    assert!(problems[0].contains("SRI SHA-256 mismatch"));

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn layer2_modular_block_eject_three_way_merge_and_safe_remove() {
    let dir = fresh_temp_dir("layer2");
    let auth = find_builtin_block("@blok/auth").unwrap();
    let v1 = with_features(&auth, "sql", &[]).unwrap();

    // 1. Eject @blok/auth with --db sql: 7 migrations, the auth/lib@1 module (3 files), 5 nodes
    // (contract + handler + test; verify-credentials @1 and @2) and 3 workflows.
    let add_report = add_block(&dir, &v1, "sql", false).unwrap();
    assert_eq!(add_report.written_files.len(), 28);
    assert!(dir.join("migrations/0001_blok_auth.sql").exists());
    assert!(dir.join("migrations/0002_blok_auth_3.sql").exists());
    assert!(dir.join("blocks/auth.block.json").exists());
    assert!(dir.join("workflows/v1/auth/me/me.json").exists());

    // 2. User customizes line 4 of `workflows/v1/auth/login/login.json`
    let login_path = dir.join("workflows/v1/auth/login/login.json");
    let original = std::fs::read_to_string(&login_path).unwrap();
    let user_edited = original.replace("\"auth/login\"", "\"company/login\"");
    std::fs::write(&login_path, &user_edited).unwrap();

    // 3. Upstream v2.1.0 updates a DIFFERENT line (workflow version: 1.0.0 -> 1.1.0) -> clean auto 3-way merge!
    let mut v2 = v1.clone();
    v2.version = "2.1.0".to_owned();
    v2.files = v1
        .files
        .iter()
        .map(|f| BlockFile {
            relative_path: f.relative_path.clone(),
            content: f.content.replace("\"1.0.0\"", "\"1.1.0\""),
        })
        .collect();
    let up = upgrade_block(&dir, "auth", &v2).unwrap();
    assert_eq!(up.from_version, v1.version);
    assert_eq!(up.to_version, "2.1.0");
    assert_eq!(up.conflicts.len(), 0);
    assert!(
        up.merged_auto
            .contains(&"workflows/v1/auth/login/login.json".to_owned())
    );
    let merged_login = std::fs::read_to_string(&login_path).unwrap();
    assert!(merged_login.contains("\"company/login\""));
    assert!(merged_login.contains("\"1.1.0\""));

    // 4. Pure 3-way merge emits conflict markers when both sides edit the same line
    let conflict = merge_three_way("a\nb\nc\n", "a\nOURS\nc\n", "a\nTHEIRS\nc\n");
    assert!(conflict.had_conflicts);
    assert!(conflict.content.contains("<<<<<<< yours"));
    assert!(conflict.content.contains(">>>>>>> upstream"));

    // 5. Safe removal keeps user-edited file when force=false, removes unmodified files
    let rem = remove_block(&dir, "auth", false).unwrap();
    assert!(
        rem.kept_modified
            .contains(&"workflows/v1/auth/login/login.json".to_owned())
    );
    assert!(login_path.exists());

    // 6. Forced removal cleans up everything
    let rem_force = remove_block(&dir, "auth", true).unwrap();
    assert!(
        rem_force
            .removed_files
            .contains(&"workflows/v1/auth/login/login.json".to_owned())
    );
    assert!(!login_path.exists());

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn layer2_upgrade_merges_user_inserted_lines_without_spurious_conflicts() {
    let dir = fresh_temp_dir("layer2-insert");
    let v1 = find_builtin_block("@blok/auth").unwrap();
    add_block(&dir, &v1, "sql", false).unwrap();

    // The user inserts a line near the top: every later line shifts down by one.
    let login_path = dir.join("workflows/v1/auth/login/login.json");
    let original = std::fs::read_to_string(&login_path).unwrap();
    let user_edited = original.replacen(
        "  \"name\": \"auth/login\",\n",
        "  \"name\": \"auth/login\",\n  \"tags\": [\"customized\"],\n",
        1,
    );
    assert_ne!(user_edited, original);
    std::fs::write(&login_path, &user_edited).unwrap();

    // Upstream changes a line BELOW the insertion.
    let mut v2 = v1.clone();
    v2.version = "2.1.0".to_owned();
    v2.files = v1
        .files
        .iter()
        .map(|f| BlockFile {
            relative_path: f.relative_path.clone(),
            content: f.content.replace("\"1.0.0\"", "\"1.1.0\""),
        })
        .collect();
    let up = upgrade_block(&dir, "auth", &v2).unwrap();
    assert!(
        up.conflicts.is_empty(),
        "spurious conflicts: {:?}",
        up.conflicts
    );
    assert!(
        up.merged_auto
            .contains(&"workflows/v1/auth/login/login.json".to_owned())
    );
    let merged = std::fs::read_to_string(&login_path).unwrap();
    assert!(!merged.contains("<<<<<<<"));
    assert!(merged.contains("\"tags\": [\"customized\"]"));
    assert!(merged.contains("\"1.1.0\""));
    assert_eq!(merged, user_edited.replace("\"1.0.0\"", "\"1.1.0\""));

    let _ = std::fs::remove_dir_all(&dir);
}

/// A block's unnumbered `migrations/<name>.sql` takes the next number after the app's own, keeps
/// that number on upgrade, is never rewritten once there (it may be applied), and stays on remove.
#[test]
fn layer2_block_migrations_are_numbered_kept_and_never_rewritten() {
    use blok_registry::BlockTemplate;
    let dir = fresh_temp_dir("layer2-migrations");
    std::fs::create_dir_all(dir.join("migrations")).unwrap();
    std::fs::write(
        dir.join("migrations/0004_orders.sql"),
        "CREATE TABLE o (id TEXT);",
    )
    .unwrap();
    let file = |path: &str, content: &str| BlockFile {
        relative_path: path.to_owned(),
        content: content.to_owned(),
    };
    let template = |version: &str, files: Vec<BlockFile>| BlockTemplate {
        name: "@blok/demo".to_owned(),
        slug: "demo".to_owned(),
        version: version.to_owned(),
        description: String::new(),
        supported_adapters: vec!["sql".to_owned()],
        required_runtimes: Vec::new(),
        files,
        adapter_files: std::collections::BTreeMap::new(),
        feature_files: std::collections::BTreeMap::new(),
    };
    let v1 = template(
        "1.0.0",
        vec![
            file("migrations/blok_demo.sql", "CREATE TABLE d (id TEXT);"),
            file("nodes/v1/demo/x.txt", "x"),
        ],
    );
    let report = add_block(&dir, &v1, "sql", false).unwrap();
    assert!(
        report
            .written_files
            .contains(&"migrations/0005_blok_demo.sql".to_owned())
    );
    assert!(dir.join("migrations/0005_blok_demo.sql").is_file());

    let v2 = template(
        "2.0.0",
        vec![
            file(
                "migrations/blok_demo.sql",
                "CREATE TABLE d (id TEXT, edited TEXT);",
            ),
            file(
                "migrations/blok_demo_2.sql",
                "ALTER TABLE d ADD COLUMN n TEXT;",
            ),
            file("nodes/v1/demo/x.txt", "x"),
        ],
    );
    let up = upgrade_block(&dir, "demo", &v2).unwrap();
    assert_eq!(up.added, vec!["migrations/0006_blok_demo_2.sql".to_owned()]);
    let first = std::fs::read_to_string(dir.join("migrations/0005_blok_demo.sql")).unwrap();
    assert_eq!(
        first, "CREATE TABLE d (id TEXT);",
        "an applied migration is never rewritten"
    );

    let removed = remove_block(&dir, "demo", true).unwrap();
    assert!(
        removed
            .removed_files
            .contains(&"nodes/v1/demo/x.txt".to_owned())
    );
    assert!(dir.join("migrations/0005_blok_demo.sql").is_file());
    assert!(dir.join("migrations/0006_blok_demo_2.sql").is_file());
    let _ = std::fs::remove_dir_all(&dir);
}

/// BLOK-753: an app on `@blok/auth` 3.6.0 gets the `auth/refresh@1` that ends with its session, with
/// no migration. An edit of its own elsewhere in the file stays; one on the same lines is a conflict
/// the upgrade reports, never a fix left out in silence.
#[test]
fn an_app_on_auth_3_6_0_gets_the_refresh_fix_by_upgrade() {
    const REFRESH: &str = "nodes/v1/auth/refresh/refresh.mjs";
    const SPEND: &str = "SET token_hash = $1, created_at = $2";
    let v3 = with_features(&find_builtin_block("@blok/auth").unwrap(), "sql", &[]).unwrap();
    let mut v360 = v3.clone();
    v360.version = "3.6.0".to_owned();
    for file in &mut v360.files {
        if file.relative_path == REFRESH {
            include_str!("auth_races/refresh-3.6.0.mjs").clone_into(&mut file.content);
        }
    }
    let upgrade = |label: &str, edit: fn(String) -> String| {
        let dir = fresh_temp_dir(label);
        add_block(&dir, &v360, "sql", false).unwrap();
        let path = dir.join(REFRESH);
        let ejected = std::fs::read_to_string(&path).unwrap();
        assert!(!ejected.contains(SPEND));
        std::fs::write(&path, edit(ejected)).unwrap();
        let report = upgrade_block(&dir, "auth", &v3).unwrap();
        assert!(report.added.is_empty(), "{label}: {:?}", report.added);
        (report, std::fs::read_to_string(&path).unwrap())
    };

    let (report, text) = upgrade("auth-753-as-is", |text| text);
    assert!(report.updated_clean.contains(&REFRESH.to_owned()));
    assert!(report.conflicts.is_empty() && text.contains(SPEND));

    let (report, text) = upgrade("auth-753-edited", |text| format!("// ours\n{text}"));
    assert!(report.merged_auto.contains(&REFRESH.to_owned()));
    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    assert!(text.starts_with("// ours\n") && text.contains(SPEND));

    let (report, text) = upgrade("auth-753-same-lines", |text| {
        text.replace("SET used_at = $1 WHERE", "SET used_at = $1, seen = 1 WHERE")
    });
    assert_eq!(report.conflicts, vec![REFRESH.to_owned()]);
    assert!(text.contains(SPEND) && text.contains("seen = 1"));
}

/// ADR 0044: an app that ejected `@blok/auth` 2.4 (tables made by its handlers, no migrations)
/// upgrades to 3.0: it gets the migrations after its own (`CREATE TABLE IF NOT EXISTS`, so its rows
/// stay), `auth/issue-session@1` and the module, keeps its edits, and gets no optional route.
#[test]
fn auth_upgrade_from_2_4_adds_migrations_and_issue_session_but_no_new_route() {
    let dir = fresh_temp_dir("auth-2-4");
    let auth = find_builtin_block("@blok/auth").unwrap();
    let v3 = with_features(&auth, "sql", &[]).unwrap();
    let mut v24 = v3.clone();
    v24.version = "2.4.0".to_owned();
    v24.files.retain(|f| {
        !f.relative_path.starts_with("migrations/")
            && !f.relative_path.contains("/lib/")
            && !f.relative_path.contains("issue-session")
    });
    std::fs::create_dir_all(dir.join("migrations")).unwrap();
    std::fs::write(
        dir.join("migrations/0001_orders.sql"),
        "CREATE TABLE orders (id TEXT);\n",
    )
    .unwrap();
    add_block(&dir, &v24, "sql", false).unwrap();
    let me = dir.join("workflows/v1/auth/me/me.json");
    let edited = std::fs::read_to_string(&me)
        .unwrap()
        .replace("\"auth/me\"", "\"who-am-i\"");
    std::fs::write(&me, &edited).unwrap();

    let manifest =
        blok_registry::BlockInstallManifest::load(&dir.join("blocks/auth.block.json")).unwrap();
    let features = installed_features("auth", manifest.files.keys());
    assert_eq!(features, Vec::<String>::new());
    let report = upgrade_block(
        &dir,
        "auth",
        &with_features(&auth, "sql", &features).unwrap(),
    )
    .unwrap();
    assert_eq!(
        (report.from_version.as_str(), report.to_version.as_str()),
        ("2.4.0", "3.7.1")
    );
    assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
    for added in [
        "migrations/0002_blok_auth.sql",
        "migrations/0003_blok_auth_3.sql",
        "nodes/v1/auth/issue-session/issue-session.mjs",
        "nodes/v1/auth/lib/lib.mjs",
    ] {
        assert!(
            report.added.contains(&added.to_owned()),
            "{added}: {:?}",
            report.added
        );
    }
    assert!(
        !report
            .added
            .iter()
            .any(|p| p.contains("code") || p.contains("totp") || p.contains("passkey"))
    );
    assert_eq!(std::fs::read_to_string(&me).unwrap(), edited);
    let users = std::fs::read_to_string(dir.join("migrations/0002_blok_auth.sql")).unwrap();
    assert!(users.contains("CREATE TABLE IF NOT EXISTS blok_auth_users"));

    // A later upgrade keeps what the project has: the numbered migrations stay as they are.
    std::fs::write(dir.join("migrations/0002_blok_auth.sql"), "-- applied\n").unwrap();
    let again = upgrade_block(&dir, "auth", &v3).unwrap();
    assert!(again.added.is_empty(), "{:?}", again.added);
    assert_eq!(
        std::fs::read_to_string(dir.join("migrations/0002_blok_auth.sql")).unwrap(),
        "-- applied\n"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
