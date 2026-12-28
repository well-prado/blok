//! What GitLab, Bitbucket and Bitbucket Data Center answer to Studio, over the same bare repository
//! as the GitHub of the tests: `git` itself speaks its protocol, and the REST shapes are the ones
//! their documents give and their servers sent (docs/guides/studio.md, CLOUD-627).
#![allow(dead_code)]

use std::io::Write;
use std::process::{Command, Stdio};

use axum::body::Bytes;
use axum::extract::{Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use base64::Engine;
use serde_json::{Value, json};

use super::github::{Asked, GitHub, Said, TOKEN};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    GitHub,
    GitLab,
    Bitbucket,
    BitbucketServer,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
            Self::Bitbucket => "bitbucket",
            Self::BitbucketServer => "bitbucket_server",
        }
    }

    pub fn repository(self) -> &'static str {
        match self {
            Self::GitLab => "loja/times/shop",
            Self::BitbucketServer => "ANA/shop",
            _ => "ana/shop",
        }
    }

    /// Where its REST API has the repository, and where `git` does.
    fn paths(self) -> (&'static str, &'static str) {
        match self {
            Self::GitHub => ("/repos/ana/shop/", "/ana/shop.git/"),
            Self::GitLab => (
                "/api/v4/projects/loja%2Ftimes%2Fshop/",
                "/loja/times/shop.git/",
            ),
            Self::Bitbucket => ("/2.0/repositories/ana/shop/", "/ana/shop.git/"),
            Self::BitbucketServer => (
                "/rest/api/1.0/projects/ANA/repos/shop/",
                "/scm/ANA/shop.git/",
            ),
        }
    }

    fn git_signed(self) -> String {
        let basic = |user: &str| {
            let both = format!("{user}:{TOKEN}");
            format!(
                "Basic {}",
                base64::engine::general_purpose::STANDARD.encode(both)
            )
        };
        match self {
            Self::GitLab => basic("oauth2"),
            Self::Bitbucket => basic("x-token-auth"),
            _ => format!("Bearer {TOKEN}"),
        }
    }
}

/// The routes of `kind` over the repository of `github`.
pub fn router(github: GitHub, kind: Kind) -> Router {
    for (key, value) in [
        ("uploadpack.allowFilter", "true"),
        ("http.receivepack", "true"),
        ("receive.denyNonFastForwards", "true"),
    ] {
        github.git(&["config", key, value]).unwrap();
    }
    Router::new().fallback(answer).with_state((github, kind))
}

async fn answer(
    State((server, kind)): State<(GitHub, Kind)>,
    Query(asked): Query<Asked>,
    headers: HeaderMap,
    request: Request,
) -> Response {
    let (head, body) = request.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    let path = head.uri.path().to_owned();
    let (rest, git) = kind.paths();
    let signed = headers.get("authorization").map(|v| v.to_str().unwrap());
    let is = |right: &str| signed == Some(right);
    if let Some(service) = path.strip_prefix(git) {
        server.note(format!("{} git {service}", head.method));
        if !is(&kind.git_signed()) {
            return (StatusCode::UNAUTHORIZED, "HTTP Basic: Access denied").into_response();
        }
        return speak(&server, service, &asked, &headers, &body);
    }
    if !is(&format!("Bearer {TOKEN}")) {
        let said = json!({ "message": "401 Unauthorized" });
        return (StatusCode::UNAUTHORIZED, Json(said)).into_response();
    }
    let body: Value = serde_json::from_slice(&body).unwrap_or_default();
    let ask = Ask {
        server: &server,
        method: head.method,
        asked: &asked,
        body: &body,
    };
    let path = percent(&path);
    let rest = percent(rest);
    let inside = path.strip_prefix(&rest);
    server.note(format!("{} {}", ask.method, inside.unwrap_or(&path)));
    let (status, said) = match (kind, inside) {
        (Kind::GitLab, Some(path)) => ask.gitlab(path),
        (Kind::Bitbucket, Some(path)) => ask.bitbucket(path),
        (Kind::BitbucketServer, Some(path)) => ask.bitbucket_server(path),
        (Kind::BitbucketServer, None) => ask.beside(&path),
        _ => (404, Value::Null),
    };
    (StatusCode::from_u16(status).unwrap(), Json(said)).into_response()
}

fn percent(path: &str) -> String {
    path.replace("%2F", "/").replace("%2f", "/")
}

/// `git`'s own side of the conversation.
fn speak(
    server: &GitHub,
    path: &str,
    asked: &Asked,
    headers: &HeaderMap,
    body: &Bytes,
) -> Response {
    let first = path == "info/refs";
    let service = if first { &asked["service"] } else { path };
    let name = service.strip_prefix("git-").unwrap();
    if name == "receive-pack" && !first {
        server.somebody_first(&pushed_to(body));
    }
    let mut command = Command::new("git");
    command.args([name, "--stateless-rpc"]);
    if first {
        command.arg("--advertise-refs");
    }
    if let Some(version) = headers.get("git-protocol") {
        command.env("GIT_PROTOCOL", version.to_str().unwrap());
    }
    let mut child = command
        .arg(&server.dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let (mut stdin, body) = (child.stdin.take().unwrap(), body.to_vec());
    let writes = std::thread::spawn(move || {
        let _ = stdin.write_all(&body);
    });
    let done = child.wait_with_output().unwrap();
    writes.join().unwrap();
    let mut said = Vec::new();
    if first {
        said.extend_from_slice(
            format!("{:04x}# service={service}\n0000", service.len() + 15).as_bytes(),
        );
    }
    said.extend(done.stdout);
    let kind = if first { "advertisement" } else { "result" };
    let kind = format!("application/x-{service}-{kind}");
    ([("content-type", kind)], said).into_response()
}

fn pushed_to(body: &[u8]) -> String {
    let head = body.split(|byte| *byte == 0).next().unwrap();
    let head = String::from_utf8_lossy(head).into_owned();
    head.rsplit("refs/heads/").next().unwrap().to_owned()
}

struct Ask<'a> {
    server: &'a GitHub,
    method: Method,
    asked: &'a Asked,
    body: &'a Value,
}

impl Ask<'_> {
    fn protected(&self) -> bool {
        self.server.rules.lock().unwrap().protected
    }

    fn pulls(&self, open: bool) -> Vec<Value> {
        let rules = self.server.rules.lock().unwrap();
        let of = |pull: &&Value| {
            let is = pull["state"] == "open";
            if open {
                is
            } else {
                !pull["merged_at"].is_null()
            }
        };
        rules.pulls.iter().rev().filter(of).cloned().collect()
    }

    fn new_pull(&self, title: &Value, from: &str, into: &str) -> Value {
        assert!(self.server.tip(from).is_some());
        self.server.new_pull(title, from, into)
    }

    /// The last commit of a pull request: where its branch is, while it is open.
    fn head(&self, pull: &Value) -> Value {
        match pull["head"]["sha"].as_str() {
            Some(joined) => json!(joined),
            None => json!(self.server.tip(pull["head"]["ref"].as_str().unwrap())),
        }
    }

    fn tests(&self) -> Option<&'static str> {
        self.server.rules.lock().unwrap().tests
    }

    fn gitlab(&self, path: &str) -> Said {
        let shown = |pull: &Value| {
            json!({ "iid": pull["number"], "title": pull["title"], "sha": self.head(pull),
                "web_url": format!("https://gitlab.example.com/loja/times/shop/-/merge_requests/{}", pull["number"]),
                "source_project_id": 7, "target_project_id": 7, "merge_status": "can_be_merged",
                "has_conflicts": !self.server.joins(pull), "detailed_merge_status": "mergeable" })
        };
        let number = path
            .strip_prefix("merge_requests/")
            .map(|n| n.parse::<usize>().unwrap());
        match (self.method.as_str(), path, number) {
            ("GET", "merge_requests", _) => {
                let ours = (
                    self.asked["source_branch"].as_str(),
                    self.asked["target_branch"].as_str(),
                );
                assert_eq!(ours, ("blok-studio/main", "main"));
                let list = self.pulls(self.asked["state"] == "opened");
                (200, list.iter().map(shown).collect())
            }
            ("POST", "merge_requests", _) => {
                let of = |key: &str| self.body[key].as_str().unwrap();
                let made = self.new_pull(
                    &self.body["title"],
                    of("source_branch"),
                    of("target_branch"),
                );
                (201, shown(&made))
            }
            ("GET", _, Some(number)) => (200, shown(&self.server.pull_of(number))),
            ("PUT", _, Some(number)) if self.body["state_event"] == "close" => {
                (200, shown(&self.server.close(number)))
            }
            ("GET", "repository/branches/main", _) => (
                200,
                json!({ "name": "main", "protected": self.protected() }),
            ),
            ("GET", _, _) if path.ends_with("/statuses") => {
                let said = self.tests().map(|tests| {
                    if tests == "failure" {
                        "failed"
                    } else {
                        "success"
                    }
                });
                let job = |status| {
                    json!({ "name": "blokctl test", "status": status, "allow_failure": false,
                    "target_url": "https://gitlab.example.com/loja/times/shop/-/jobs/1" })
                };
                (200, said.into_iter().map(job).collect())
            }
            _ => (404, json!({ "message": "404 Not Found" })),
        }
    }

    /// A build as both Bitbuckets tell of it.
    fn builds(&self) -> Said {
        let said = self.tests().map(|tests| {
            if tests == "failure" {
                "FAILED"
            } else {
                "SUCCESSFUL"
            }
        });
        let build = |state| json!({ "key": "t", "name": "blokctl test", "state": state, "url": "https://ci.example.com/1" });
        (
            200,
            json!({ "values": said.into_iter().map(build).collect::<Value>() }),
        )
    }

    fn bitbucket(&self, path: &str) -> Said {
        let shown = |pull: &Value| {
            // It gives the first letters of a commit.
            let head = self.head(pull);
            let head = &head.as_str().unwrap()[..12];
            json!({ "id": pull["number"], "title": pull["title"],
                "links": { "html": { "href": format!("https://bitbucket.org/ana/shop/pull-requests/{}", pull["number"]) } },
                "source": { "commit": { "hash": head }, "repository": { "full_name": "ana/shop" } } })
        };
        match (self.method.as_str(), path) {
            ("GET", "pullrequests") => {
                let which = &self.asked["q"];
                assert!(
                    which.contains("source.branch.name=\"blok-studio/main\""),
                    "{which}"
                );
                let list = self.pulls(which.contains("\"OPEN\""));
                (
                    200,
                    json!({ "values": list.iter().map(shown).collect::<Value>() }),
                )
            }
            ("POST", "pullrequests") => {
                let of = |key: &str| self.body[key]["branch"]["name"].as_str().unwrap();
                let made = self.new_pull(&self.body["title"], of("source"), of("destination"));
                (201, shown(&made))
            }
            ("POST", _) if path.ends_with("/decline") => {
                let number = path.split('/').nth(1).unwrap().parse().unwrap();
                (200, shown(&self.server.close(number)))
            }
            ("GET", _) if path.ends_with("/mergeability/checks") => {
                let number = path.split('/').nth(1).unwrap().parse().unwrap();
                let joins = self.server.joins(&self.server.pull_of(number));
                let reason = if joins { "clean" } else { "conflicts" };
                let checks = json!([{ "type": "pullrequest_state_check", "status": "PASSED" },
                    { "type": "git_mergeability_check", "reason": reason }]);
                (200, json!({ "values": checks }))
            }
            ("GET", "branch-restrictions") => {
                let rule = json!({ "kind": "push", "branch_match_kind": "glob", "pattern": "main", "users": [] });
                let rules: Vec<Value> = self.protected().then_some(rule).into_iter().collect();
                (200, json!({ "values": rules }))
            }
            ("GET", _) if path.ends_with("/statuses") => self.builds(),
            _ => (
                404,
                json!({ "type": "error", "error": { "message": "Resource not found" } }),
            ),
        }
    }

    fn bitbucket_server(&self, path: &str) -> Said {
        let shown = |pull: &Value| {
            let at = |branch: &Value| json!({ "id": format!("refs/heads/{}", branch.as_str().unwrap()), "repository": { "id": 3 } });
            let mut from = at(&pull["head"]["ref"]);
            from["latestCommit"] = self.head(pull);
            json!({ "id": pull["number"], "version": 4, "title": pull["title"], "fromRef": from, "toRef": at(&pull["base"]),
                "links": { "self": [{ "href": format!("https://git.example.com/projects/ANA/repos/shop/pull-requests/{}", pull["number"]) }] } })
        };
        let parts: Vec<&str> = path.split('/').collect();
        let number = parts.get(1).and_then(|n| n.parse::<usize>().ok());
        match (self.method.as_str(), parts[0], number, parts.get(2)) {
            ("GET", "pull-requests", None, _) => {
                assert_eq!(self.asked["at"], "refs/heads/blok-studio/main");
                let list = self.pulls(self.asked["state"] == "OPEN");
                (
                    200,
                    json!({ "values": list.iter().map(shown).collect::<Value>() }),
                )
            }
            ("POST", "pull-requests", None, _) => {
                let of = |key: &str| {
                    let id = self.body[key]["id"].as_str().unwrap();
                    id.strip_prefix("refs/heads/").unwrap().to_owned()
                };
                let made = self.new_pull(&self.body["title"], &of("fromRef"), &of("toRef"));
                (201, shown(&made))
            }
            ("GET", "pull-requests", Some(number), None) => {
                (200, shown(&self.server.pull_of(number)))
            }
            ("GET", "pull-requests", Some(number), Some(&"merge")) => {
                let joins = self.server.joins(&self.server.pull_of(number));
                (200, json!({ "canMerge": joins, "conflicted": !joins }))
            }
            ("POST", "pull-requests", Some(number), Some(&"decline")) => {
                assert_eq!(self.asked["version"], "4");
                (200, shown(&self.server.close(number)))
            }
            _ => (404, json!({ "errors": [{ "message": "Not here." }] })),
        }
    }

    /// Bitbucket Data Center's rules and builds are each an API of their own.
    fn beside(&self, path: &str) -> Said {
        if path.starts_with("/rest/build-status/1.0/commits/") {
            return self.builds();
        }
        assert_eq!(
            path,
            "/rest/branch-permissions/2.0/projects/ANA/repos/shop/restrictions"
        );
        let rule = json!({ "type": "pull-request-only",
            "matcher": { "id": "refs/heads/main", "type": { "id": "BRANCH" } } });
        let rules: Vec<Value> = self.protected().then_some(rule).into_iter().collect();
        (200, json!({ "values": rules }))
    }
}
