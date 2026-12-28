//! The pipelines of `docs/guides/pipelines.md` run as a CI runs them (CLOUD-626): a fresh clone whose
//! `origin` holds the CI's own Git token, and a stand-in for the panel that keeps what it is sent.
//! The one line not run is the one that installs `blokctl`: the freshly built one is on `PATH`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const TOKEN: &str = "bkc_0123456789abcdef";
const INSTALL: &str =
    "curl -fsSL https://raw.githubusercontent.com/well-prado/blok/main/install.sh | sh";

type Seen = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// A panel that knows one token and one project, and says each deploy is live.
fn panel() -> (String, Seen) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let seen: Seen = Arc::default();
    let (base, kept) = (url.clone(), Arc::clone(&seen));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                continue;
            }
            let what = line.rsplit_once(' ').unwrap().0.to_owned();
            let mut size = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.trim().is_empty() {
                    break;
                }
                let (name, value) = header.split_once(':').unwrap();
                if name.eq_ignore_ascii_case("content-length") {
                    size = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; size];
            reader.read_exact(&mut body).unwrap();
            let (status, answer) = answer(&base, &what, &body);
            kept.lock().unwrap().push((what, body));
            let answer = answer.to_string();
            write!(
                &stream,
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{answer}",
                answer.len()
            )
            .unwrap();
        }
    });
    (url, seen)
}

fn answer(base: &str, what: &str, body: &[u8]) -> (&'static str, Value) {
    let ok = |v: Value| ("200 OK", v);
    match what {
        "POST /v1/tokens/exchange" => {
            let sent: Value = serde_json::from_slice(body).unwrap();
            if sent["token"] == TOKEN {
                ok(json!({ "token": "jwt", "expiresIn": 900, "email": "ana@example.com" }))
            } else {
                (
                    "401 Unauthorized",
                    json!({ "error": "unauthorized", "message": "Unknown token." }),
                )
            }
        }
        "POST /v1/cli/projects" => ok(
            json!({ "project_id": "prj_1", "slug": "shop", "created": false, "adopted": false, "team_id": "team_1" }),
        ),
        "GET /v1/projects/prj_1/settings" => ok(json!({ "env": [] })),
        "POST /v1/projects/prj_1/uploads" => {
            ok(json!({ "upload_url": format!("{base}/upload"), "source_path": "source/1.tar.gz" }))
        }
        "PUT /upload" => ok(json!({})),
        "POST /v1/projects/prj_1/cli-deploys" => ok(json!({ "deploy_id": "dep_1", "n": 7 })),
        "GET /v1/deploys/dep_1" => {
            ok(json!({ "status": "live", "n": 7, "url": "https://shop.example.com" }))
        }
        _ => ("404 Not Found", json!({ "error": "not_found" })),
    }
}

/// The commands of the pipeline in the guide's block `file=<path>`, in order, and its `KEY: value` lines
/// named `BLOK_*`, which the CI sets.
fn pipeline(path: &str) -> (Vec<String>, Vec<(String, String)>) {
    let guide = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/guides/pipelines.md");
    let guide = std::fs::read_to_string(guide).unwrap();
    let block = guide
        .split_once(&format!("```yaml file={path}\n"))
        .unwrap_or_else(|| panic!("the guide has no {path}"))
        .1;
    let block = block.split_once("\n```").unwrap().0;
    let (mut commands, mut vars, mut script) = (Vec::new(), Vec::new(), false);
    for line in block.lines().map(str::trim) {
        if let Some(command) = line.strip_prefix("- run: ") {
            commands.push(command.to_owned());
        } else if script && let Some(command) = line.strip_prefix("- ") {
            commands.push(command.to_owned());
        } else {
            script = line == "script:";
            if let Some((key, value)) = line.split_once(": ")
                && key.starts_with("BLOK_")
                && !value.contains("secrets.")
            {
                vars.push((key.to_owned(), value.to_owned()));
            }
        }
    }
    (commands, vars)
}

fn run(dir: &Path, program: &str, args: &[&str]) {
    let out = Command::new(program)
        .args(args)
        .current_dir(dir)
        .output()
        .unwrap();
    assert!(out.status.success(), "{program} {args:?}: {out:?}");
}

/// An app in a repository, and the clone a CI makes of it.
fn checkout(name: &str) -> (PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("blok-pipeline-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    run(&root, BIN, &["new", "shop", "--blueprint", "api"]);
    let app = root.join("shop");
    std::fs::write(app.join(".env.local"), "SECRET=never").unwrap();
    run(&app, "git", &["init", "--quiet", "-b", "main"]);
    run(&app, "git", &["add", "-A"]);
    let who = ["-c", "user.name=Ana", "-c", "user.email=ana@example.com"];
    let commit = ["commit", "--quiet", "-m", "Take orders"];
    run(&app, "git", &[&who[..], &commit[..]].concat());
    let from = format!("file://{}", app.display());
    run(
        &root,
        "git",
        &["clone", "--quiet", "--depth", "1", &from, "ci"],
    );
    let ci = root.join("ci");
    let origin = "https://gitlab-ci-token:glcbt-secret@git.corp.example/acme/shop.git";
    run(&ci, "git", &["remote", "set-url", "origin", origin]);
    (root, ci)
}

fn run_pipeline(path: &str, root: &Path, ci: &Path, panel: &str, token: &str) -> Output {
    let (commands, vars) = pipeline(path);
    assert!(
        commands.iter().any(|c| c == INSTALL),
        "{path}: {commands:?}"
    );
    let script: String = commands
        .iter()
        .filter(|c| *c != INSTALL)
        .map(|c| c.replace("https://cloud.tetrix.pro", panel) + "\n")
        .collect();
    let mut paths = vec![Path::new(BIN).parent().unwrap().to_path_buf()];
    paths.extend(std::env::split_paths(&std::env::var_os("PATH").unwrap()));
    let mut job = Command::new("bash");
    job.args(["-eo", "pipefail", "-c", &script])
        .current_dir(ci)
        .env("PATH", std::env::join_paths(paths).unwrap())
        .env("HOME", root)
        .env("GITHUB_ENV", root.join("github-env"))
        .env("BLOK_CLOUD_TOKEN", token)
        .env_remove("BLOK_CLOUD_URL")
        .env_remove("DATABASE_URL")
        .env("BLOK_NO_UPDATE_CHECK", "1");
    for (key, value) in vars {
        job.env(key, value.replace("https://cloud.tetrix.pro", panel));
    }
    job.output().unwrap()
}

fn deploys_with(path: &str, name: &str) {
    let (root, ci) = checkout(name);
    let (url, seen) = panel();
    let out = run_pipeline(path, &root, &ci, &url, TOKEN);
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{path}: {said}");
    assert!(said.contains("https://shop.example.com"), "{said}");
    assert!(!said.contains(TOKEN), "{said}");

    let seen = seen.lock().unwrap();
    let sent = |what: &str| -> Value {
        let (_, body) = seen
            .iter()
            .find(|(w, _)| w == what)
            .unwrap_or_else(|| panic!("{path} never asked {what}"));
        serde_json::from_slice(body).unwrap()
    };
    assert_eq!(
        sent("POST /v1/cli/projects")["origin"]["url"],
        "https://git.corp.example/acme/shop.git"
    );
    let deploy = sent("POST /v1/projects/prj_1/cli-deploys");
    assert_eq!(deploy["message"], "Take orders");
    assert_eq!(deploy["sha"].as_str().unwrap().len(), 40);
    let (_, archive) = seen.iter().find(|(w, _)| w == "PUT /upload").unwrap();
    let archive_path = root.join("sent.tar.gz");
    std::fs::write(&archive_path, archive).unwrap();
    let list = Command::new("tar")
        .args(["tzf", archive_path.to_str().unwrap()])
        .output()
        .unwrap();
    let list = String::from_utf8_lossy(&list.stdout).into_owned();
    assert!(list.contains("blok.json"), "{list}");
    assert!(!list.contains(".env.local"), "{list}");
    // The CI's own access to its Git server never leaves it.
    let leaked = seen
        .iter()
        .any(|(_, body)| String::from_utf8_lossy(body).contains("glcbt-secret"));
    assert!(!leaked, "{path} sent the CI's Git token");
    drop(seen);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn gitlab_ci_deploys() {
    deploys_with(".gitlab-ci.yml", "gitlab");
}

#[test]
fn bitbucket_pipelines_deploys() {
    deploys_with("bitbucket-pipelines.yml", "bitbucket");
}

#[test]
fn github_actions_deploys() {
    deploys_with(".github/workflows/deploy.yml", "actions");
}

#[test]
fn an_app_that_fails_its_check_or_a_wrong_token_publishes_nothing() {
    let (root, ci) = checkout("refused");
    let (url, seen) = panel();
    let out = run_pipeline(".gitlab-ci.yml", &root, &ci, &url, "bkc_revoked");
    assert!(!out.status.success());
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(
        said.contains("make a new one on the panel's Tokens page"),
        "{said}"
    );
    let asked: Vec<String> = seen.lock().unwrap().drain(..).map(|(w, _)| w).collect();
    assert_eq!(asked, ["POST /v1/tokens/exchange"]);

    std::fs::create_dir_all(ci.join("workflows/v1/broken")).unwrap();
    std::fs::write(ci.join("workflows/v1/broken/broken.json"), "{").unwrap();
    let out = run_pipeline(".gitlab-ci.yml", &root, &ci, &url, TOKEN);
    assert!(!out.status.success());
    assert_eq!(seen.lock().unwrap().len(), 0);
    let _ = std::fs::remove_dir_all(&root);
}
