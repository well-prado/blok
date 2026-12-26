//! `blokctl upgrade` on a project that ejected all 8 `@blok/*` blocks at an older release and
//! then changed them heavily: every edit survives, and every real conflict is reported (BLOK-38).
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::{BlokError, HostOs};
use blok_engine::FakeBinaryProbe;
use blok_registry::{
    BlockTemplate, add_block, block_features, builtin_block_catalog, find_builtin_block,
    with_features,
};
use clap::Parser;

/// The line an older release had at the end of each changed file; this release dropped it.
const OLD_TAIL: &str = "OLD-RELEASE-TAIL";

async fn run(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("node", "v22.14.0");
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(Cli::parse_from(full), dir, &probe).await
}

fn read(dir: &Path, rel: &str) -> String {
    std::fs::read_to_string(dir.join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
}

fn write(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The project database when the block keeps rows, else its first adapter (`@blok/storage`: s3).
fn adapter(template: &BlockTemplate) -> &str {
    let sql = template.supported_adapters.iter().find(|a| *a == "sql");
    sql.unwrap_or(&template.supported_adapters[0])
}

/// `template` as an older release shipped it: version 1.0.0, and every file but the node
/// tests carries one more line at its end (so this release changed each of them).
fn older(template: &BlockTemplate) -> BlockTemplate {
    let mut old = template.clone();
    "1.0.0".clone_into(&mut old.version);
    old.files = template.files_for(adapter(template));
    old.adapter_files.clear();
    for file in &mut old.files {
        if !file.relative_path.ends_with(".test.json") {
            file.content = format!("{}{OLD_TAIL}\n", file.content);
        }
    }
    old
}

/// `template` with every feature an app may have at once (`tenants` and `provider` exclude each other).
fn with_every_feature(template: &BlockTemplate) -> BlockTemplate {
    let with: Vec<String> = block_features(&template.slug)
        .iter()
        .filter(|f| f.name != "tenants")
        .map(|f| f.name.to_owned())
        .collect();
    with_features(template, adapter(template), &with).unwrap()
}

/// What the developer did to the ejected files, and what each file must hold afterwards.
#[derive(Default)]
struct Edits {
    /// (file, a text the developer wrote in it, which must still be there).
    kept: Vec<(String, String)>,
    /// Files the developer deleted or moved that this release changed: reported, not recreated.
    gone_changed: Vec<String>,
    /// A file deleted that this release left as it was: stays deleted, nothing to report.
    gone_same: Vec<String>,
    /// Files where the developer changed the very lines this release changed.
    conflicts: Vec<String>,
    /// Where the developer moved a workflow (old path, new path).
    moved: Vec<(String, String)>,
}

impl Edits {
    fn edit(&mut self, dir: &Path, rel: &str, from: &str, to: &str) {
        let text = read(dir, rel);
        if !text.contains(from) {
            return;
        }
        write(dir, rel, &text.replacen(from, to, 1));
        self.kept.push((rel.to_owned(), to.to_owned()));
    }

    /// Handlers get a line on top, contracts a new description, workflows a new route.
    fn everyday(&mut self, dir: &Path, slug: &str, rel: &str) {
        if is_handler(rel) {
            let mark = format!("// {slug}: audit hook added by the app");
            write(dir, rel, &format!("{mark}\n{}", read(dir, rel)));
            self.kept.push((rel.to_owned(), mark));
        } else if rel.ends_with(".contract.json") {
            self.edit(dir, rel, "\"description\": \"", "\"description\": \"(app) ");
        } else if rel.starts_with("workflows/") {
            self.edit(dir, rel, "\"path\": \"/", "\"path\": \"/v2/");
        }
    }

    /// The developer rewrote the last line, which this release removed.
    fn conflict(&mut self, dir: &Path, rel: &str) {
        let mine = "APP-OWN-TAIL";
        write(dir, rel, &read(dir, rel).replace(OLD_TAIL, mine));
        self.kept.push((rel.to_owned(), mine.to_owned()));
        self.conflicts.push(rel.to_owned());
    }

    fn delete(&mut self, dir: &Path, rel: &str, changed_upstream: bool) {
        std::fs::remove_file(dir.join(rel)).unwrap();
        self.kept.retain(|(f, _)| f != rel);
        if changed_upstream {
            self.gone_changed.push(rel.to_owned());
        } else {
            self.gone_same.push(rel.to_owned());
        }
    }

    /// Moves a workflow to another folder (its id changes with it).
    fn rename(&mut self, dir: &Path, rel: &str) {
        let stem = Path::new(rel).file_stem().unwrap().to_string_lossy();
        let to = rel.replace(
            &format!("/{stem}/{stem}.json"),
            &format!("/{stem}-app/{stem}-app.json"),
        );
        assert_ne!(to, rel);
        write(dir, &to, &read(dir, rel));
        std::fs::remove_file(dir.join(rel)).unwrap();
        for (f, _) in &mut self.kept {
            if f == rel {
                f.clone_from(&to);
            }
        }
        self.gone_changed.push(rel.to_owned());
        self.moved.push((rel.to_owned(), to));
    }
}

fn first<'a>(files: &'a [String], suffix: &str) -> &'a str {
    files
        .iter()
        .find(|f| f.ends_with(suffix))
        .unwrap_or_else(|| panic!("no {suffix} in {files:?}"))
}

/// Ejects every block at its older release and edits it the way an app does.
fn eject_and_edit(dir: &Path) -> Edits {
    let mut edits = Edits::default();
    for template in builtin_block_catalog() {
        let report = add_block(
            dir,
            &older(&with_every_feature(&template)),
            adapter(&template),
            false,
        )
        .unwrap();
        let files = report.written_files;
        for rel in &files {
            edits.everyday(dir, &template.slug, rel);
        }
        match template.slug.as_str() {
            "auth" => {
                edits.conflict(dir, first(&files, ".mjs"));
                edits.conflict(dir, first(&files, ".contract.json"));
            }
            "billing" => {
                let wf = files.iter().find(|f| f.starts_with("workflows/")).unwrap();
                edits.rename(dir, wf);
            }
            "storage" => edits.delete(dir, first(&files, ".mjs"), true),
            "teams" => edits.delete(dir, first(&files, ".test.json"), false),
            _ => {}
        }
    }
    let migration = "migrations/9000_app_audit.sql";
    let sql = "CREATE TABLE app_audit (id TEXT PRIMARY KEY);\n";
    write(dir, migration, sql);
    edits.kept.push((migration.to_owned(), sql.to_owned()));
    edits
}

fn project(label: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-upgrade-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[tokio::test]
async fn upgrading_every_edited_block_keeps_every_edit_and_reports_every_conflict() {
    let dir = project("all-blocks");
    run(&dir, &["init", ".", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let edits = eject_and_edit(&dir);

    let err = run(&dir, &["upgrade", "--no-self", "--skip-connectors"])
        .await
        .unwrap_err();
    let report = err.message.clone();
    assert_eq!(err.code, "upgrade_conflicts", "{report}");
    for template in builtin_block_catalog() {
        let line = format!("Upgraded {} (1.0.0 -> {})", template.name, template.version);
        assert!(report.contains(&line), "{line} missing:\n{report}");
    }
    for (rel, mark) in &edits.kept {
        let text = read(&dir, rel);
        assert!(text.contains(mark.as_str()), "{rel} lost {mark:?}:\n{text}");
    }
    for rel in &edits.conflicts {
        let text = read(&dir, rel);
        assert!(
            text.contains("<<<<<<< yours") && text.contains(">>>>>>> upstream"),
            "{rel}"
        );
        assert!(
            report.contains(rel.as_str()),
            "{rel} not reported:\n{report}"
        );
    }
    for rel in &edits.gone_changed {
        assert!(!dir.join(rel).exists(), "{rel} came back");
        let proposal = format!(".blok/upgrade/{rel}");
        assert!(!read(&dir, &proposal).contains(OLD_TAIL), "{proposal}");
        assert!(
            report.contains(rel.as_str()),
            "{rel} not reported:\n{report}"
        );
    }
    for rel in &edits.gone_same {
        assert!(!dir.join(rel).exists(), "{rel} came back");
        assert!(!report.contains(rel.as_str()), "{rel} reported:\n{report}");
    }
    // Every other file of every block took this release's change.
    for template in builtin_block_catalog() {
        for file in template.files_for(adapter(&template)) {
            let rel = &file.relative_path;
            if edits.conflicts.contains(rel) || !dir.join(rel).exists() {
                continue;
            }
            assert!(
                !read(&dir, rel).contains(OLD_TAIL),
                "{rel} kept the old line"
            );
        }
    }

    resolve_by_hand(&dir, &edits);
    // The agent's model is a catalog node: a scripted one stands in for it.
    let model = dir.join("nodes/v1/openai/chat");
    std::fs::create_dir_all(&model).unwrap();
    for (name, text) in [
        ("chat.mjs", include_str!("agent_model/chat.mjs")),
        (
            "chat.contract.json",
            include_str!("agent_model/chat.contract.json"),
        ),
    ] {
        std::fs::write(model.join(name), text).unwrap();
    }
    run(&dir, &["check"]).await.unwrap();
    let again = run(&dir, &["upgrade", "--no-self", "--skip-connectors"])
        .await
        .unwrap();
    for template in builtin_block_catalog() {
        let line = format!("{} {}: up to date", template.name, template.version);
        assert!(again.contains(&line), "{line} missing:\n{again}");
    }
    // Only the lines given up in a conflict are gone.
    for (rel, mark) in &edits.kept {
        if mark != "APP-OWN-TAIL" {
            assert!(
                read(&dir, rel).contains(mark.as_str()),
                "{rel} lost {mark:?}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What the developer does next: keeps the new version in each conflict, merges the new
/// version of a moved workflow into its new place and takes back the deleted handler.
fn resolve_by_hand(dir: &Path, edits: &Edits) {
    for rel in &edits.conflicts {
        let text = read(dir, rel);
        let start = text.find("<<<<<<< yours").unwrap();
        let mid = text.find("=======\n").unwrap();
        let end = text.find(">>>>>>> upstream\n").unwrap();
        let upstream = &text[mid + "=======\n".len()..end];
        let rest = &text[end + ">>>>>>> upstream\n".len()..];
        write(dir, rel, &format!("{}{upstream}{rest}", &text[..start]));
    }
    for (from, to) in &edits.moved {
        let moved = read(dir, to).replace(&format!("{OLD_TAIL}\n"), "");
        write(dir, to, &moved);
        std::fs::remove_file(dir.join(".blok/upgrade").join(from)).unwrap();
    }
    for rel in edits.gone_changed.iter().filter(|r| is_handler(r)) {
        let proposal = dir.join(".blok/upgrade").join(rel);
        std::fs::rename(proposal, dir.join(rel)).unwrap();
    }
}

#[tokio::test]
async fn an_edited_block_without_its_eject_copy_conflicts_instead_of_losing_the_edits() {
    let dir = project("no-base");
    run(&dir, &["init", ".", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    let mail = builtin_block_catalog()
        .into_iter()
        .find(|b| b.slug == "mail")
        .unwrap();
    let files = add_block(&dir, &older(&mail), adapter(&mail), false)
        .unwrap()
        .written_files;
    let mut edits = Edits::default();
    for rel in &files {
        edits.everyday(&dir, "mail", rel);
    }
    assert_ne!(edits.kept.len(), 0, "no file kept an edit");
    // A clone of the app without `.blok/blocks-base/` (not committed, or deleted).
    std::fs::remove_dir_all(dir.join(".blok/blocks-base")).unwrap();

    let err = run(&dir, &["upgrade", "block", "@blok/mail"])
        .await
        .unwrap_err();
    assert_eq!(err.code, "upgrade_conflicts", "{}", err.message);
    for (rel, mark) in &edits.kept {
        let text = read(&dir, rel);
        assert!(text.contains(mark.as_str()), "{rel} lost {mark:?}:\n{text}");
        assert!(text.contains("<<<<<<< yours"), "{rel}:\n{text}");
        assert!(err.message.contains(rel.as_str()), "{}", err.message);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

fn is_handler(rel: &str) -> bool {
    Path::new(rel).extension().is_some_and(|e| e == "mjs")
}

/// An app with `--with tenants` stays one: the upgrade brings the tenant files of the new release,
/// never the block's plain ones, which would let one tenant's e-mail reach another's user.
#[tokio::test]
async fn upgrading_an_app_with_tenants_keeps_its_users_apart() {
    let dir = project("tenants");
    run(&dir, &["init", ".", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    std::fs::remove_dir_all(dir.join("workflows/v1/hello")).unwrap();
    let tenants = ["code", "tenants"].map(str::to_owned);
    let auth = with_features(&find_builtin_block("auth").unwrap(), "sql", &tenants).unwrap();
    add_block(&dir, &older(&auth), "sql", false).unwrap();
    let rules = blok_registry::feature_access("auth", &tenants).unwrap();
    let mut project: serde_json::Value = serde_json::from_str(&read(&dir, "blok.json")).unwrap();
    project["access"] = serde_json::from_str(rules).unwrap();
    write(&dir, "blok.json", &project.to_string());

    let report = run(&dir, &["upgrade", "--no-self", "--skip-connectors"])
        .await
        .unwrap_or_else(|e| panic!("{}", e.message));
    assert!(report.contains("Upgraded @blok/auth (1.0.0 ->"), "{report}");
    for file in auth.files_for("sql") {
        let path = &file.relative_path;
        if path.starts_with("nodes/") || path.starts_with("workflows/") {
            let ejected = file.content.replace("{{ADAPTER}}", "sql");
            assert_eq!(read(&dir, path), ejected, "{path}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
