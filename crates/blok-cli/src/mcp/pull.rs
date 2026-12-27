//! `blokctl mcp pr` (BLOK-481): a proposed draft as a pull request. It commits in a worktree of
//! its own, on top of the base branch as it is on `origin`, so the person's checkout, their branch
//! and what they have not committed stay as they are.

use std::fmt::Write as _;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use blok_domain::BlokError;
use serde_json::{Value, json};

use super::draft::{Draft, Proposed, refused};
use super::shown;
use crate::commands::cloud_api::github_repo;
use crate::project::cli_io;

/// What the person typed.
pub(super) struct Ask {
    pub(super) base: Option<String>,
    pub(super) branch: Option<String>,
}

/// Pushes the draft on a branch and opens the pull request, then deletes the draft.
pub(super) fn open(
    project: &Path,
    draft: &Draft,
    proposed: &Proposed,
    ask: Ask,
) -> Result<String, BlokError> {
    let git = |args: &[&str]| run(project, args);
    // The address as written, too: a git set up with `insteadOf` answers the one it uses.
    let origin = [
        git(&["remote", "get-url", "origin"])?,
        git(&["config", "--get", "remote.origin.url"]).unwrap_or_default(),
    ];
    let folder = git(&["rev-parse", "--show-prefix"])?;
    let base = match ask.base {
        Some(base) => named(base)?,
        None => default_branch(project)?,
    };
    let branch = named(ask.branch.unwrap_or_else(|| format!("blok/{}", draft.name)))?;
    let taken = git(&["ls-remote", "--heads", "origin", &head(&branch)])?;
    if !taken.is_empty() {
        let message = format!("The branch {branch} is on origin already.");
        return Err(
            refused("branch_exists", message).with_remediation("name another with --branch")
        );
    }
    git(&["fetch", "--quiet", "origin", &head(&base)])?;
    let title = one_line(&proposed.title);
    let body = body(draft, proposed);
    let tree = Worktree::add(project)?;
    let changes = draft.write_to(&tree.dir.join(&folder), &format!("{base} on origin"))?;
    // Only the draft's own files: a hook or a filter may leave others.
    let mut add = vec!["add", "--all", "--"];
    let paths: Vec<String> = changes
        .iter()
        .map(|c| format!(":(top,literal){folder}{}", c.path))
        .collect();
    add.extend(paths.iter().map(String::as_str));
    run(&tree.dir, &add)?;
    let message = format!("{title}\n\n{body}");
    run(&tree.dir, &["commit", "--quiet", "--message", &message])?;
    let to = format!("HEAD:{}", head(&branch));
    run(&tree.dir, &["push", "--quiet", "origin", &to])?;
    drop(tree);
    draft.discard()?;
    let mut out = format!("Pushed {} file(s) on the branch {branch}.\n", changes.len());
    let _ = match origin.iter().find_map(|address| github_repo(address)) {
        Some(repo) => match request(&repo, &base, &branch, &title, &body) {
            Ok(url) => writeln!(out, "Opened {url}"),
            Err(why) => writeln!(
                out,
                "The pull request is not open yet ({why}). Open it here:\n{}",
                compare(&repo, &base, &branch, &title, &body)
            ),
        },
        None => writeln!(
            out,
            "origin is not on GitHub: open the merge request there, into {base}.\n\n{title}\n\n{body}"
        ),
    };
    Ok(out)
}

fn head(branch: &str) -> String {
    format!("refs/heads/{branch}")
}

/// A branch git takes, and never an option of the commands it is given to.
fn named(branch: String) -> Result<String, BlokError> {
    let good = !branch.starts_with('-')
        && Command::new("git")
            .args(["check-ref-format", &head(&branch)])
            .status()
            .is_ok_and(|status| status.success());
    if good {
        return Ok(branch);
    }
    let message = format!("\"{branch}\" is not a branch name.");
    Err(refused("invalid_branch", message))
}

/// The branch `origin` shows first, asked of it: what a clone remembers may be old.
fn default_branch(project: &Path) -> Result<String, BlokError> {
    let said = run(project, &["ls-remote", "--symref", "origin", "HEAD"])?;
    said.lines()
        .find_map(|line| line.strip_prefix("ref: refs/heads/")?.split('\t').next())
        .map(str::to_owned)
        .ok_or_else(|| {
            refused(
                "no_base_branch",
                "origin does not say which branch is its main one.",
            )
            .with_remediation("name it with --base")
        })
}

/// What git printed, or its own words when it refused.
fn run(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let out = Command::new("git")
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| cli_io("run git", &e))?;
    if out.status.success() {
        return Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned());
    }
    let why = String::from_utf8_lossy(&out.stderr);
    let message = format!("git {} failed: {}", args[0], why.trim());
    Err(refused("git_failed", message))
}

/// A checkout of what was just fetched, gone when dropped.
struct Worktree {
    project: PathBuf,
    dir: PathBuf,
}

impl Worktree {
    fn add(project: &Path) -> Result<Self, BlokError> {
        let nanos = chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default();
        let dir = std::env::temp_dir().join(format!("blok-pr-{}-{nanos}", std::process::id()));
        let tree = Self {
            project: project.to_path_buf(),
            dir,
        };
        let at = tree.dir.to_string_lossy();
        let add = ["worktree", "add", "--quiet", "--detach", &at, "FETCH_HEAD"];
        run(project, &add)?;
        Ok(tree)
    }
}

impl Drop for Worktree {
    fn drop(&mut self) {
        let at = self.dir.to_string_lossy();
        let _ = run(&self.project, &["worktree", "remove", "--force", &at]);
    }
}

fn one_line(text: &str) -> String {
    let words: Vec<&str> = text.split_whitespace().collect();
    shown(&words.join(" "))
}

/// The description, the notes, and who wrote it.
fn body(draft: &Draft, proposed: &Proposed) -> String {
    let mut out = shown(proposed.description.trim());
    if !proposed.notes.is_empty() {
        out.push_str("\n\nNotes:\n");
        for note in &proposed.notes {
            let _ = write!(out, "\n- {}", one_line(note));
        }
    }
    let _ = write!(
        out,
        "\n\nAn AI agent wrote this in the draft `{}` of `blokctl mcp`. `blokctl check` and the tests passed there.",
        draft.name
    );
    out
}

/// Opens it through GitHub's own `gh`, which is signed in as the person.
fn request(
    repo: &str,
    base: &str,
    branch: &str,
    title: &str,
    body: &str,
) -> Result<String, String> {
    let path = format!("repos/{repo}/pulls");
    let mut gh = Command::new("gh")
        .args(["api", "--method", "POST", &path, "--input", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|_| "gh is not installed".to_owned())?;
    let ask = json!({ "title": title, "body": body, "head": branch, "base": base }).to_string();
    if let Some(mut to) = gh.stdin.take() {
        // One that ended early says why below.
        let _ = to.write_all(ask.as_bytes());
    }
    let out = gh.wait_with_output().map_err(|e| e.to_string())?;
    let answer: Value = serde_json::from_slice(&out.stdout).unwrap_or_default();
    match answer["html_url"].as_str() {
        Some(url) if out.status.success() => Ok(url.to_owned()),
        _ => {
            let why = String::from_utf8_lossy(&out.stderr);
            Err(format!("gh: {}", why.lines().next().unwrap_or_default()))
        }
    }
}

/// GitHub's page for a new pull request, filled in.
fn compare(repo: &str, base: &str, branch: &str, title: &str, body: &str) -> String {
    let [base, branch, title, body] = [base, branch, title, body].map(in_url);
    format!(
        "https://github.com/{repo}/compare/{base}...{branch}?expand=1&title={title}&body={body}"
    )
}

fn in_url(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, byte| {
        if byte.is_ascii_alphanumeric() || b"-_.~/".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
        out
    })
}
