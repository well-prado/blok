//! A GitHub for the tests: its REST routes that Studio uses, over a real bare repository, so the
//! commits, the joins and the refusals are Git's own.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use serde_json::{Value, json};

pub const TOKEN: &str = "github_pat_only_for_this_test";

pub type Said = (u16, Value);
pub type Asked = std::collections::BTreeMap<String, String>;

#[derive(Default)]
pub struct Rules {
    pub protected: bool,
    /// What the repository's tests say of any commit: `success`, `failure`, or none ran.
    pub tests: Option<&'static str>,
    /// Texts somebody else commits to Studio's branch just before it is moved: `(file, text)`.
    pub first: VecDeque<(String, String)>,
    pub pulls: Vec<Value>,
    /// How many times each route was asked.
    pub asked: Vec<String>,
}

#[derive(Clone)]
pub struct GitHub {
    pub dir: PathBuf,
    pub base: String,
    pub rules: Arc<Mutex<Rules>>,
}

fn run(dir: &Path, args: &[&str], input: &str, index: Option<&Path>) -> Result<Vec<u8>, String> {
    let mut command = Command::new("git");
    command
        .current_dir(dir)
        .args(["-c", "commit.gpgsign=false"]);
    for who in ["AUTHOR", "COMMITTER"] {
        command.env(format!("GIT_{who}_NAME"), "Bia Reis");
        command.env(format!("GIT_{who}_EMAIL"), "bia@example.com");
    }
    if let Some(index) = index {
        command.env("GIT_INDEX_FILE", index);
    }
    let mut child = command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);
    let done = child.wait_with_output().unwrap();
    if done.status.success() {
        return Ok(done.stdout);
    }
    Err(String::from_utf8_lossy(&done.stderr).into_owned())
}

impl GitHub {
    /// A repository `ana/shop` whose `main` holds `files`.
    pub async fn with(files: &[(&str, &str)]) -> Self {
        let own = |github: Self| {
            let routes = axum::routing::any(answer);
            Router::new()
                .route("/repos/ana/shop/*path", routes)
                .with_state(github)
        };
        Self::behind(files, own).await
    }

    /// The same repository, answered for by the routes that `router` makes.
    pub async fn behind(files: &[(&str, &str)], router: impl Fn(Self) -> Router) -> Self {
        let dir = tempfile::tempdir().unwrap().keep();
        run(&dir, &["init", "-q", "--bare", "-b", "main"], "", None).unwrap();
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let github = Self {
            dir,
            base: format!("http://{}", socket.local_addr().unwrap()),
            rules: Arc::default(),
        };
        github.edit("main", files);
        let router = router(github.clone());
        tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
        github
    }

    pub fn git(&self, args: &[&str]) -> Result<String, String> {
        let said = run(&self.dir, args, "", None)?;
        Ok(String::from_utf8_lossy(&said).trim_end().to_owned())
    }

    pub fn text(&self, branch: &str, file: &str) -> Option<String> {
        let said = run(&self.dir, &["show", &format!("{branch}:{file}")], "", None).ok()?;
        String::from_utf8(said).ok()
    }

    pub fn tip(&self, branch: &str) -> Option<String> {
        self.git(&[
            "rev-parse",
            "--verify",
            "-q",
            &format!("refs/heads/{branch}"),
        ])
        .ok()
    }

    /// `git log` of a branch in `format`, the newest first.
    pub fn log(&self, branch: &str, format: &str) -> Vec<String> {
        let said = self.git(&["log", &format!("--format={format}"), branch]);
        said.unwrap().lines().map(str::to_owned).collect()
    }

    /// Every file any commit of the repository ever held.
    pub fn ever(&self) -> String {
        self.git(&["log", "--all", "-m", "--name-only", "--format="])
            .unwrap()
    }

    /// Somebody's own commit, from their computer; an empty text takes the file away.
    pub fn edit(&self, branch: &str, files: &[(&str, &str)]) -> String {
        let old = self.tip(branch);
        let base = old.clone().map(|old| format!("{old}^{{tree}}"));
        let entries: Vec<Value> = files
            .iter()
            .map(|(path, text)| match *text {
                "" => json!({ "path": path, "sha": null }),
                text => json!({ "path": path, "content": text }),
            })
            .collect();
        let tree = self.tree(base.as_deref(), &entries);
        let parents: Vec<&str> = old.as_deref().into_iter().collect();
        let commit = self.commit(&tree, &parents, "Edit by hand");
        let at = format!("refs/heads/{branch}");
        self.git(&["update-ref", &at, &commit]).unwrap();
        commit
    }

    fn commit(&self, tree: &str, parents: &[&str], message: &str) -> String {
        let mut args = vec!["commit-tree", tree, "-m", message];
        for parent in parents {
            args.extend(["-p", parent]);
        }
        self.git(&args).unwrap()
    }

    fn tree(&self, base: Option<&str>, entries: &[Value]) -> String {
        let index = tempfile::tempdir().unwrap();
        let index = index.path().join("index");
        let git = |args: &[&str], input: &str| {
            let said = run(&self.dir, args, input, Some(&index)).unwrap();
            String::from_utf8(said).unwrap().trim_end().to_owned()
        };
        git(&["read-tree", base.unwrap_or("--empty")], "");
        for entry in entries {
            let path = entry["path"].as_str().unwrap();
            if let Some(text) = entry["content"].as_str() {
                let blob = git(&["hash-object", "-w", "--stdin"], text);
                let info = format!("100644,{blob},{path}");
                git(&["update-index", "--add", "--cacheinfo", &info], "");
            } else {
                git(&["rm", "-q", "--cached", path], "");
            }
        }
        git(&["write-tree"], "")
    }

    /// The pull request `number` joined as one commit of its own, as GitHub's squash does.
    pub fn squash(&self, number: usize) {
        let mut rules = self.rules.lock().unwrap();
        let pull = &mut rules.pulls[number - 1];
        let head = self.tip(pull["head"]["ref"].as_str().unwrap()).unwrap();
        let main = self.tip("main").unwrap();
        let tree = self.git(&["merge-tree", "--write-tree", &main, &head]);
        let commit = self.commit(tree.unwrap().lines().next().unwrap(), &[&main], "Squash");
        self.git(&["update-ref", "refs/heads/main", &commit])
            .unwrap();
        pull["state"] = json!("closed");
        pull["merged_at"] = json!("2026-12-27T00:00:00Z");
        pull["head"]["sha"] = json!(head);
    }

    pub fn asked(&self, what: &str) -> usize {
        let rules = self.rules.lock().unwrap();
        rules
            .asked
            .iter()
            .filter(|one| one.starts_with(what))
            .count()
    }

    fn is_before(&self, old: &str, new: &str) -> bool {
        self.git(&["merge-base", "--is-ancestor", old, new]).is_ok()
    }

    fn branch(&self, name: &str) -> Said {
        let Some(commit) = self.tip(name) else {
            return (404, json!({ "message": "Branch not found" }));
        };
        let tree = self.git(&["rev-parse", &format!("{commit}^{{tree}}")]);
        let protected = name == "main" && self.rules.lock().unwrap().protected;
        let commit = json!({ "sha": commit, "commit": { "tree": { "sha": tree.unwrap() } } });
        (
            200,
            json!({ "name": name, "protected": protected, "commit": commit }),
        )
    }

    fn compare(&self, both: &str) -> Said {
        let (base, head) = both.split_once("...").unwrap();
        let count = |range: String| {
            let said = self.git(&["rev-list", "--count", &range]).unwrap();
            said.parse::<u64>().unwrap()
        };
        let from = self.git(&["merge-base", base, head]).unwrap();
        let names = self.git(&["diff", "--name-status", "-M", &from, head]);
        let names = names.unwrap();
        let file = |line: &str| {
            let parts: Vec<&str> = line.split('\t').collect();
            let status = match parts[0].chars().next().unwrap() {
                'A' => "added",
                'D' => "removed",
                'R' => "renamed",
                _ => "modified",
            };
            let old = (parts.len() > 2).then(|| parts[1]);
            json!({ "filename": parts[parts.len() - 1], "previous_filename": old,
                "status": status, "additions": 1, "deletions": 1 })
        };
        let range = format!("{base}..{head}");
        let log = self.git(&[
            "log",
            "--reverse",
            "--format=%H%x00%an%x00%aI%x00%s",
            &range,
        ]);
        let commit = |line: &str| {
            let parts: Vec<&str> = line.split('\0').collect();
            json!({ "sha": parts[0], "commit": { "message": parts[3],
                "author": { "name": parts[1], "date": parts[2] } } })
        };
        let commits: Vec<Value> = log.unwrap().lines().map(commit).collect();
        let files: Vec<Value> = names.lines().map(file).collect();
        let body = json!({
            "ahead_by": count(range), "behind_by": count(format!("{head}..{base}")),
            "merge_base_commit": { "sha": from }, "files": files, "commits": commits,
        });
        (200, body)
    }

    /// Joins `head` into the branch `into`.
    fn merge(&self, body: &Value) -> Said {
        let (into, head) = (
            body["base"].as_str().unwrap(),
            body["head"].as_str().unwrap(),
        );
        if into == "main" && self.rules.lock().unwrap().protected {
            let message = "Changes must be made through a pull request (protected branch).";
            return (403, json!({ "message": message }));
        }
        let old = self.tip(into).unwrap();
        if self.is_before(head, &old) {
            return (204, Value::Null);
        }
        let Ok(tree) = self.git(&["merge-tree", "--write-tree", &old, head]) else {
            return (409, json!({ "message": "Merge conflict" }));
        };
        let message = body["commit_message"].as_str().unwrap();
        let commit = self.commit(tree.lines().next().unwrap(), &[&old, head], message);
        let at = format!("refs/heads/{into}");
        self.git(&["update-ref", &at, &commit]).unwrap();
        (201, json!({ "sha": commit }))
    }

    fn new_commit(&self, body: &Value) -> Said {
        let index = tempfile::tempdir().unwrap();
        let author = &body["author"];
        let mut command = Command::new("git");
        command.current_dir(&self.dir).args([
            "-c",
            "commit.gpgsign=false",
            "commit-tree",
            body["tree"].as_str().unwrap(),
            "-m",
            body["message"].as_str().unwrap(),
        ]);
        for parent in body["parents"].as_array().unwrap() {
            command.args(["-p", parent.as_str().unwrap()]);
        }
        for who in ["AUTHOR", "COMMITTER"] {
            command.env(format!("GIT_{who}_NAME"), author["name"].as_str().unwrap());
            command.env(
                format!("GIT_{who}_EMAIL"),
                author["email"].as_str().unwrap(),
            );
        }
        let done = command.env("HOME", index.path()).output().unwrap();
        assert!(done.status.success());
        let sha = String::from_utf8(done.stdout).unwrap().trim().to_owned();
        (201, json!({ "sha": sha }))
    }

    /// Somebody else's commit, when the test has one waiting.
    pub fn somebody_first(&self, branch: &str) {
        let first = self.rules.lock().unwrap().first.pop_front();
        if let Some((file, text)) = first {
            if self.tip(branch).is_none() {
                let main = self.tip("main").unwrap();
                let at = format!("refs/heads/{branch}");
                self.git(&["update-ref", &at, &main]).unwrap();
            }
            self.edit(branch, &[(&file, &text)]);
        }
    }

    pub fn note(&self, asked: String) {
        self.rules.lock().unwrap().asked.push(asked);
    }

    pub fn new_pull(&self, title: &Value, from: &str, into: &str) -> Value {
        let mut rules = self.rules.lock().unwrap();
        let number = rules.pulls.len() + 1;
        let pull = json!({ "number": number, "title": title, "state": "open", "merged_at": null,
            "head": { "ref": from }, "base": into });
        rules.pulls.push(pull.clone());
        pull
    }

    pub fn pull_of(&self, number: usize) -> Value {
        self.rules.lock().unwrap().pulls[number - 1].clone()
    }

    pub fn close(&self, number: usize) -> Value {
        let mut rules = self.rules.lock().unwrap();
        rules.pulls[number - 1]["state"] = json!("closed");
        rules.pulls[number - 1].clone()
    }

    pub fn joins(&self, pull: &Value) -> bool {
        let head = pull["head"]["ref"].as_str().unwrap();
        self.git(&["merge-tree", "--write-tree", "main", head])
            .is_ok()
    }

    /// Makes a branch, or moves it forward and never elsewhere.
    fn move_ref(&self, branch: &str, new: &str, made: bool) -> Said {
        self.somebody_first(branch);
        let old = self.tip(branch);
        match &old {
            Some(_) if made => return (422, json!({ "message": "Reference already exists" })),
            Some(old) if !self.is_before(old, new) => {
                return (422, json!({ "message": "Update is not a fast forward" }));
            }
            _ => {}
        }
        // Only from what was looked at: two that come together are not both first.
        let at = format!("refs/heads/{branch}");
        let old = old.unwrap_or_else(|| "0".repeat(40));
        match self.git(&["update-ref", &at, new, &old]) {
            Ok(_) => (200, json!({ "ref": at })),
            Err(_) => (422, json!({ "message": "Reference cannot be updated" })),
        }
    }

    fn pull(&self, method: &Method, path: &str, asked: &Asked, body: &Value) -> Said {
        let mut rules = self.rules.lock().unwrap();
        let number: Option<usize> = path.strip_prefix("pulls/").and_then(|n| n.parse().ok());
        match (method.as_str(), number) {
            ("GET", None) => {
                let of = |pull: &&Value| pull["state"] == asked["state"].as_str();
                (200, rules.pulls.iter().rev().filter(of).cloned().collect())
            }
            ("POST", None) => {
                drop(rules);
                let of = |key: &str| body[key].as_str().unwrap();
                let mut pull = self.new_pull(&body["title"], of("head"), of("base"));
                let number = pull["number"].clone();
                pull["html_url"] = json!(format!("https://github.com/ana/shop/pull/{number}"));
                (201, pull)
            }
            ("PATCH", Some(number)) => {
                rules.pulls[number - 1]["state"] = body["state"].clone();
                (200, rules.pulls[number - 1].clone())
            }
            (_, Some(number)) => {
                let mut pull = rules.pulls[number - 1].clone();
                let head = self.tip(pull["head"]["ref"].as_str().unwrap()).unwrap();
                let joins = self.git(&["merge-tree", "--write-tree", "main", &head]);
                pull["mergeable"] = json!(joins.is_ok());
                (200, pull)
            }
            _ => (405, Value::Null),
        }
    }

    fn checks(&self) -> Said {
        let tests = self.rules.lock().unwrap().tests;
        let run = |said| {
            json!({ "name": "blokctl test", "conclusion": said,
            "html_url": "https://github.com/ana/shop/actions/runs/1" })
        };
        let runs: Vec<Value> = tests.into_iter().map(run).collect();
        (200, json!({ "check_runs": runs }))
    }

    fn content(&self, path: &str, asked: &Asked) -> Said {
        use base64::Engine;
        match self.text(&asked["ref"], path) {
            Some(text) => {
                let packed = base64::engine::general_purpose::STANDARD.encode(text);
                (200, json!({ "content": packed }))
            }
            None => (404, json!({ "message": "Not Found" })),
        }
    }
}

async fn answer(
    State(github): State<GitHub>,
    method: Method,
    UrlPath(path): UrlPath<String>,
    Query(asked): Query<Asked>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let log = format!("{method} {path}");
    github.rules.lock().unwrap().asked.push(log);
    let signed = headers.get("authorization").map(|v| v.to_str().unwrap());
    if signed != Some(format!("Bearer {TOKEN}").as_str()) {
        let body = json!({ "message": "Bad credentials" });
        return (StatusCode::UNAUTHORIZED, Json(body)).into_response();
    }
    if let Some(commit) = path.strip_prefix("zipball/") {
        let prefix = format!("--prefix=ana-shop-{commit}/");
        let zip = run(
            &github.dir,
            &["archive", "--format=zip", &prefix, commit],
            "",
            None,
        );
        return zip.unwrap().into_response();
    }
    let body: Value = serde_json::from_str(&body).unwrap_or_default();
    let after = |start: &str| path.strip_prefix(start);
    let (status, said) = if let Some(name) = after("branches/") {
        github.branch(name)
    } else if let Some(both) = after("compare/") {
        github.compare(both)
    } else if let Some(file) = after("contents/") {
        github.content(file, &asked)
    } else if path.starts_with("pulls") {
        github.pull(&method, &path, &asked, &body)
    } else if path.ends_with("/check-runs") {
        github.checks()
    } else if path.ends_with("/status") {
        (200, json!({ "statuses": [] }))
    } else if path == "merges" {
        github.merge(&body)
    } else if path == "git/trees" {
        let entries = body["tree"].as_array().unwrap();
        (
            201,
            json!({ "sha": github.tree(body["base_tree"].as_str(), entries) }),
        )
    } else if path == "git/commits" {
        github.new_commit(&body)
    } else if path == "git/refs" {
        let branch = body["ref"].as_str().unwrap().strip_prefix("refs/heads/");
        github.move_ref(branch.unwrap(), body["sha"].as_str().unwrap(), true)
    } else if let Some(branch) = after("git/refs/heads/") {
        assert_eq!(body["force"], false, "a branch is never forced");
        github.move_ref(branch, body["sha"].as_str().unwrap(), false)
    } else {
        (404, json!({ "message": "Not Found" }))
    };
    (StatusCode::from_u16(status).unwrap(), Json(said)).into_response()
}
