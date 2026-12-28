//! A deployed app's Studio writes the project's repository (BLOK-458): the real `blokctl studio
//! serve` against a GitHub, a GitLab, a Bitbucket and a Bitbucket Data Center (CLOUD-627) whose
//! commits, joins and refusals are Git's own.
#![cfg(target_os = "linux")]
// A scenario is one story, told in order.
#![allow(clippy::unwrap_used, clippy::panic, clippy::cognitive_complexity)]

#[path = "support/github.rs"]
mod github;
#[path = "support/git_servers.rs"]
mod servers;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use blok_store_sql::SqlStore;
use github::{GitHub, TOKEN};
use reqwest::{Client, Method};
use serde_json::{Value, json};
use servers::Kind;

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const BRANCH: &str = "blok-studio/main";
const PAY: &str = "workflows/v1/pay/pay.json";
const SHIP: &str = "workflows/v1/ship/ship.json";

/// A workflow that answers `says`, at `path`.
fn workflow(name: &str, says: &str) -> String {
    let http = json!({ "method": "GET", "path": format!("/{name}") });
    let workflow = json!({ "name": name, "version": "1.0.0", "description": "Says a word.",
        "trigger": { "http": http }, "steps": [{ "name": "word", "node": "data/map@1", "inputs": { "says": says } }],
        "result": { "ok": true } });
    format!("{}\n", serde_json::to_string_pretty(&workflow).unwrap())
}

/// Studio does the same on every server.
macro_rules! on_every_server {
    ($($scenario:ident)*) => { $(
        mod $scenario {
            use super::Kind;
            #[tokio::test(flavor = "multi_thread")]
            async fn on_github() {
                super::$scenario(Kind::GitHub).await;
            }
            #[tokio::test(flavor = "multi_thread")]
            async fn on_gitlab() {
                super::$scenario(Kind::GitLab).await;
            }
            #[tokio::test(flavor = "multi_thread")]
            async fn on_bitbucket() {
                super::$scenario(Kind::Bitbucket).await;
            }
            #[tokio::test(flavor = "multi_thread")]
            async fn on_bitbucket_server() {
                super::$scenario(Kind::BitbucketServer).await;
            }
        }
    )* };
}

on_every_server! {
    a_save_is_a_commit_and_publishing_deploys_it
    two_people_never_erase_each_other
    a_protected_branch_takes_a_pull_request_only
    a_commit_holds_only_workflows_and_their_drawing
    what_was_deployed_since_is_joined_and_a_discard_goes_back_to_it
    new_workflows_are_checked_together_and_an_old_version_comes_back
    without_a_repository_or_its_token_nothing_is_edited_and_it_says_why
    a_query_goes_in_the_commit_of_its_workflow
    a_file_that_is_too_large_is_left_as_it_is
}

struct Process(Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// The app's folder as its image has it, and its repository, where it is in `services/shop`.
struct Shop {
    dir: tempfile::TempDir,
    github: GitHub,
}

struct Studio {
    _process: Process,
    base: String,
    key: String,
}

fn write(root: &Path, file: &str, text: &str) {
    let path = root.join(file);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn in_repository(file: &str) -> String {
    format!("services/shop/{file}")
}

impl Shop {
    /// With `more` in `"studio": { "git" }`.
    async fn new(on: Kind, more: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let project = json!({ "name": "shop", "version": "1.0.0", "runtimes": {} });
        let (pay, sent) = (workflow("pay", "paid"), workflow("ship", "shipped"));
        let files = [
            ("services/shop/blok.json", project.to_string()),
            ("services/shop/workflows/v1/pay/pay.json", pay.clone()),
            ("services/shop/workflows/v1/ship/ship.json", sent.clone()),
            ("README.md", "The shop.\n".to_owned()),
        ];
        let files: Vec<(&str, &str)> = files.iter().map(|(f, t)| (*f, t.as_str())).collect();
        let github = match on {
            Kind::GitHub => GitHub::with(&files).await,
            _ => GitHub::behind(&files, |repository| servers::router(repository, on)).await,
        };
        let mut git = json!({ "server": on.name(), "repository": on.repository(),
            "folder": "services/shop" });
        let at = if on == Kind::GitHub { "api" } else { "url" };
        git[at] = json!(github.base);
        for (key, value) in more.as_object().into_iter().flatten() {
            git[key] = value.clone();
        }
        let mut deployed = project;
        if more.is_object() {
            deployed["studio"] = json!({ "git": git });
        }
        write(dir.path(), "blok.json", &deployed.to_string());
        write(dir.path(), PAY, &pay);
        write(dir.path(), SHIP, &sent);
        let shop = Self { dir, github };
        shop.connect(TOKEN);
        let db = SqlStore::connect(&shop.dsn()).await.unwrap();
        db.close().await;
        shop
    }

    fn connect(&self, token: &str) {
        let connections = json!({ "connections": {
            "studio-git": { "provider": "github", "fields": { "token": token } } } });
        let file = ".blok/connections.secret.json";
        write(self.dir.path(), file, &connections.to_string());
    }

    fn dsn(&self) -> String {
        let at = self.dir.path().join("app.sqlite");
        format!("sqlite://{}?mode=rwc", at.display())
    }

    fn blokctl(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BIN);
        command.current_dir(self.dir.path()).args(args);
        for name in ["BLOK_JWT_SECRET", "BLOK_JWT_JWKS_URL", "PORT"] {
            command.env_remove(name);
        }
        command.env("DATABASE_URL", self.dsn());
        command
    }

    fn log(&self) -> PathBuf {
        self.dir.path().join("log")
    }

    async fn start(&self, args: &[&str]) -> (Process, String) {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port().to_string();
        drop(free);
        let log = std::fs::File::options()
            .create(true)
            .append(true)
            .open(self.log());
        let child = self
            .blokctl(args)
            .args(["--host", "127.0.0.1", "--port", &port])
            // The model of a test is on this machine.
            .env("BLOK_HTTP_ALLOW_PRIVATE", "1")
            .env("NO_PROXY", "127.0.0.1")
            .stdout(Stdio::null())
            .stderr(log.unwrap())
            .spawn();
        let process = Process(child.unwrap());
        let base = format!("http://127.0.0.1:{port}");
        for _ in 0..300 {
            let ready = Client::new().get(format!("{base}/ready")).send().await;
            if ready.is_ok_and(|r| r.status().is_success()) {
                return (process, base);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{}", std::fs::read_to_string(self.log()).unwrap());
    }

    /// Studio in a process of its own, open to `who`.
    async fn studio(&self, who: &str) -> Studio {
        let args = [
            "studio",
            "keys",
            "add",
            "--name",
            who,
            "--can",
            "edit,seeValues",
            "--json",
        ];
        let made = self.blokctl(&args).output().unwrap();
        let made: Value = serde_json::from_slice(&made.stdout).unwrap();
        let (process, base) = self.start(&["studio", "serve"]).await;
        Studio {
            _process: process,
            base,
            key: made["secret"].as_str().unwrap().to_owned(),
        }
    }

    fn branch(&self, file: &str) -> Option<String> {
        self.github.text(BRANCH, &in_repository(file))
    }
}

impl Studio {
    async fn ask(&self, method: Method, path: &str, body: Value) -> (u16, Value) {
        let url = format!("{}/__blok/api/v1{path}", self.base);
        let ask = Client::new().request(method, url).bearer_auth(&self.key);
        let answer = ask.json(&body).send().await.unwrap();
        let status = answer.status().as_u16();
        (status, answer.json().await.unwrap_or_default())
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.ask(Method::GET, path, Value::Null).await;
        assert_eq!(status, 200, "{path}: {body}");
        body
    }

    /// Saves `text` over the file as it is now.
    async fn save(&self, file: &str, text: &str) -> (u16, Value) {
        let (_, open) = self
            .ask(Method::GET, &format!("/files/{file}"), Value::Null)
            .await;
        self.put(file, text, &open["hash"]).await
    }

    async fn put(&self, file: &str, text: &str, base: &Value) -> (u16, Value) {
        let body = json!({ "text": text, "base": base });
        self.ask(Method::PUT, &format!("/files/{file}"), body).await
    }

    async fn publish(&self, more: Value) -> (u16, Value) {
        let waiting = self.get("/publish").await;
        let mut body = json!({ "head": waiting["head"] });
        for (key, value) in more.as_object().unwrap() {
            body[key] = value.clone();
        }
        self.ask(Method::POST, "/publish", body).await
    }
}

fn names(waiting: &Value) -> Vec<&str> {
    let files = waiting["files"].as_array().unwrap();
    files.iter().map(|f| f["file"].as_str().unwrap()).collect()
}

async fn a_save_is_a_commit_and_publishing_deploys_it(on: Kind) {
    let shop = Shop::new(on, json!({ "publish": "merge" })).await;
    let studio = shop.studio("Ana").await;
    let about = studio.get("").await;
    let can = &about["can"];
    let may = [&can["edit"], &can["publish"], &can["try"], &can["test"]];
    assert_eq!(may, [true, true, false, false], "{about}");
    assert_eq!(names(&studio.get("/publish").await), Vec::<&str>::new());

    let main = shop.github.tip("main");
    let (status, saved) = studio.save(PAY, &workflow("pay", "thanks")).await;
    assert_eq!(status, 200, "{saved}");
    let head = shop.github.tip(BRANCH).unwrap();
    assert_eq!(saved["commit"], head);
    assert!(shop.branch(PAY).unwrap().contains("thanks"));
    assert_eq!(
        shop.github.log(BRANCH, "%an <%ae> %s")[0],
        format!("Ana <studio@blok.invalid> Edit {PAY}")
    );
    // Neither what runs nor the branch that is deployed changed.
    assert_eq!(shop.github.tip("main"), main);
    let here = std::fs::read_to_string(shop.dir.path().join(PAY)).unwrap();
    assert!(here.contains("paid"));

    shop.github.rules.lock().unwrap().tests = Some("failure");
    let waiting = studio.get("/publish").await;
    assert_eq!(names(&waiting), [PAY]);
    assert_eq!(waiting["commits"][0]["by"], "Ana");
    assert_eq!(waiting["problems"], json!([]));
    assert_eq!(
        (&waiting["how"], &waiting["conflict"]),
        (&json!("merge"), &json!(false))
    );
    let file = studio.get(&format!("/publish/files/{PAY}")).await;
    let diff = file["diff"].as_str().unwrap();
    assert!(
        diff.contains("\n-") && diff.contains("paid") && diff.contains("thanks"),
        "{diff}"
    );

    // Its tests failed: not without saying so.
    tokio::time::sleep(Duration::from_secs(11)).await;
    let (status, why) = studio.publish(json!({})).await;
    assert_eq!((status, &why["error"]), (409, &json!("not_ready")), "{why}");
    assert_eq!(why["tests"]["state"], "failed");
    let (status, done) = studio
        .publish(json!({ "anyway": true, "message": "Thank them" }))
        .await;
    assert_eq!((status, &done["how"]), (200, &json!("merge")), "{done}");
    let live = shop.github.text("main", &in_repository(PAY)).unwrap();
    assert!(live.contains("thanks"));
    assert_eq!(names(&studio.get("/publish").await), Vec::<&str>::new());
}

async fn two_people_never_erase_each_other(on: Kind) {
    let shop = Shop::new(on, json!({})).await;
    let (ana, bia) = (shop.studio("Ana").await, shop.studio("Bia").await);
    let seen = ana.get(&format!("/files/{PAY}")).await["hash"].clone();
    let also = bia.get(&format!("/files/{SHIP}")).await["hash"].clone();

    // At the same time, in two processes, each a file of their own.
    let (pay, sent) = (workflow("pay", "from Ana"), workflow("ship", "from Bia"));
    let both = tokio::join!(ana.put(PAY, &pay, &seen), bia.put(SHIP, &sent, &also));
    assert_eq!((both.0.0, both.1.0), (200, 200), "{both:?}");
    assert!(shop.branch(PAY).unwrap().contains("from Ana"));
    assert!(shop.branch(SHIP).unwrap().contains("from Bia"));

    // The same file: the second is told, and what the first saved stays.
    let (status, why) = bia.put(PAY, &workflow("pay", "from Bia"), &seen).await;
    assert_eq!(
        (status, &why["error"]),
        (409, &json!("file_changed")),
        "{why}"
    );
    assert!(shop.branch(PAY).unwrap().contains("from Ana"));

    // Somebody else pushes between the look and the save: another file, and then the same one.
    let push = |file: &str, says: &str| {
        let text = workflow("x", says);
        let mut rules = shop.github.rules.lock().unwrap();
        rules.first.push_back((in_repository(file), text));
    };
    push("workflows/v1/x/x.json", "pushed");
    let (status, said) = ana.save(PAY, &workflow("pay", "again")).await;
    assert_eq!(status, 200, "{said}");
    assert!(
        shop.branch("workflows/v1/x/x.json")
            .unwrap()
            .contains("pushed")
    );
    assert!(shop.branch(PAY).unwrap().contains("again"));
    push(PAY, "pushed over");
    let (status, why) = ana.save(PAY, &workflow("pay", "lost?")).await;
    assert_eq!(
        (status, &why["error"]),
        (409, &json!("file_changed")),
        "{why}"
    );
    assert!(shop.branch(PAY).unwrap().contains("pushed over"));
}

async fn a_protected_branch_takes_a_pull_request_only(on: Kind) {
    let shop = Shop::new(on, json!({ "publish": "merge" })).await;
    shop.github.rules.lock().unwrap().protected = true;
    let studio = shop.studio("Ana").await;
    let main = shop.github.tip("main");
    studio.save(PAY, &workflow("pay", "one")).await;
    let waiting = studio.get("/publish").await;
    assert_eq!(
        (&waiting["protected"], &waiting["ways"]),
        (&json!(true), &json!(["pull_request"]))
    );
    let (status, why) = studio.publish(json!({ "how": "merge" })).await;
    assert_eq!(
        (status, &why["error"]),
        (409, &json!("branch_protected")),
        "{why}"
    );
    let pushes = shop.github.asked("POST git git-receive-pack");
    let sent = shop.github.asked("POST merges") + pushes;
    let saved = usize::from(on != Kind::GitHub);
    assert_eq!(sent, saved, "the server is not even asked");
    assert_eq!(shop.github.tip("main"), main);

    let ask = json!({ "how": "pull_request", "message": "Say one\n\nIt was wrong." });
    let (status, made) = studio.publish(ask.clone()).await;
    assert_eq!((status, &made["made"]), (200, &json!(true)), "{made}");
    assert_eq!(made["pull"]["title"], "Say one");
    // What is saved next goes in the same one.
    studio.save(SHIP, &workflow("ship", "two")).await;
    let (_, again) = studio.publish(ask).await;
    assert_eq!(
        (&again["made"], &again["pull"]["number"]),
        (&json!(false), &json!(1))
    );
    assert_eq!(shop.github.tip("main"), main);

    // Joined on GitHub as one commit, which keeps none of Studio's: the next save starts there.
    shop.github.squash(1);
    tokio::time::sleep(Duration::from_secs(16)).await;
    assert_eq!(names(&studio.get("/publish").await), Vec::<&str>::new());
    let (status, said) = studio.save(PAY, &workflow("pay", "three")).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(names(&studio.get("/publish").await), [PAY]);
}

async fn a_commit_holds_only_workflows_and_their_drawing(on: Kind) {
    let shop = Shop::new(on, json!({})).await;
    let studio = shop.studio("Ana <ana@example.com>").await;
    let draft = json!({ "text": workflow("later", "draft") });
    let later = "workflows/v1/later/later.json";
    let (status, kept) = studio
        .ask(Method::PUT, &format!("/drafts/{later}"), draft)
        .await;
    assert_eq!(status, 200, "{kept}");
    let drawing = json!({ "blocks": { "a": [1, 2] } });
    let (status, _) = studio
        .ask(Method::PUT, &format!("/layout/{PAY}"), drawing.clone())
        .await;
    assert_eq!(status, 200);
    assert_eq!(shop.github.tip(BRANCH), None, "neither is a commit");

    // Another process has both, and the next save takes the drawing along.
    drop(studio);
    let studio = shop.studio("Ana").await;
    assert_eq!(studio.get("/drafts").await["drafts"][0]["file"], later);
    assert_eq!(
        studio.get(&format!("/layout/{PAY}")).await["layout"],
        drawing
    );
    let (status, said) = studio.save(PAY, &workflow("pay", "new")).await;
    assert_eq!(status, 200, "{said}");
    let mv = json!({ "action": "move", "file": SHIP, "to": "workflows/v1/send/send.json" });
    let (status, said) = studio.ask(Method::POST, "/changes", mv).await;
    assert_eq!(status, 200, "{said}");
    let gone = json!({ "action": "delete", "file": "workflows/v1/send/send.json" });
    let (status, said) = studio.ask(Method::POST, "/changes", gone).await;
    assert_eq!((status, said.get("trash")), (200, None), "{said}");
    let case = json!({ "workflow": "workflows/pay@1", "name": "x", "run": "r" });
    let (status, why) = studio.ask(Method::POST, "/tests/cases", case).await;
    assert_eq!((status, &why["error"]), (422, &json!("real_data")), "{why}");

    let ever = shop.github.ever();
    let mut held: Vec<&str> = ever.lines().filter(|line| !line.is_empty()).collect();
    held.sort_unstable();
    held.dedup();
    let ours = [
        "workflows/v1/pay/pay.json",
        "studio/layout/v1/pay/pay.json",
        "workflows/v1/ship/ship.json",
        "workflows/v1/send/send.json",
        "blok.json",
    ]
    .map(in_repository);
    let strange: Vec<_> = held
        .iter()
        .filter(|f| **f != "README.md" && !ours.iter().any(|o| o == *f))
        .collect();
    assert!(strange.is_empty(), "{strange:?}");
    let log = std::fs::read_to_string(shop.log()).unwrap();
    assert!(!log.contains(TOKEN));
}

async fn what_was_deployed_since_is_joined_and_a_discard_goes_back_to_it(on: Kind) {
    let shop = Shop::new(on, json!({})).await;
    let studio = shop.studio("Ana").await;
    studio.save(PAY, &workflow("pay", "one")).await;
    let sent = workflow("ship", "by hand");
    shop.github.edit("main", &[(&in_repository(SHIP), &sent)]);
    // Over the newest, without a word.
    let (status, said) = studio.save(PAY, &workflow("pay", "two")).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(shop.branch(SHIP).unwrap(), sent);
    assert_eq!(names(&studio.get("/publish").await), [PAY]);

    // The same place, changed on both sides: said, and never settled by itself.
    let theirs = workflow("pay", "by hand");
    shop.github.edit("main", &[(&in_repository(PAY), &theirs)]);
    let (status, why) = studio.publish(json!({ "how": "merge" })).await;
    assert_eq!(
        (status, &why["error"]),
        (409, &json!("publish_conflict")),
        "{why}"
    );
    assert_eq!(
        shop.github.text("main", &in_repository(PAY)).unwrap(),
        theirs
    );

    let head = shop.github.tip(BRANCH).unwrap();
    let (status, why) = studio
        .ask(Method::DELETE, "/publish?head=older", Value::Null)
        .await;
    assert_eq!(
        (status, &why["error"]),
        (409, &json!("head_changed")),
        "{why}"
    );
    let (_, made) = studio.publish(json!({ "how": "pull_request" })).await;
    assert_eq!(made["made"], true, "{made}");
    assert_eq!(studio.get("/publish").await["conflict"], true);
    let path = format!("/publish?head={head}");
    let (status, done) = studio.ask(Method::DELETE, &path, Value::Null).await;
    assert_eq!((status, &done["discarded"]), (200, &json!(head)), "{done}");
    assert_eq!(names(&studio.get("/publish").await), Vec::<&str>::new());
    assert_eq!(shop.branch(PAY).unwrap(), theirs);
    assert_eq!(
        shop.github.rules.lock().unwrap().pulls[0]["state"],
        "closed"
    );
    let history = shop.github.log(BRANCH, "%H");
    assert!(
        history.contains(&head),
        "what was saved stays in the history"
    );
}

async fn new_workflows_are_checked_together_and_an_old_version_comes_back(on: Kind) {
    let shop = Shop::new(on, json!({ "publish": "merge" })).await;
    // The app that runs records the release that is live.
    let app = shop.start(&["serve"]).await;
    let studio = shop.studio("Ana").await;
    let version = loop {
        let list = studio.get("/history?workflow=workflows/pay@1").await;
        if let Some(version) = list["versions"][0]["version"].as_str() {
            break version.to_owned();
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    drop(app);
    let call = |of: &str| {
        let steps = json!([{ "name": "ask", "node": of, "inputs": {} }]);
        json!({ "name": "both", "version": "1.0.0", "description": "Calls another.",
            "trigger": { "http": { "method": "GET", "path": "/both" } }, "steps": steps,
            "result": { "ok": true } })
        .to_string()
    };
    let inner = json!({ "name": "inner", "version": "1.0.0", "description": "Is called.",
        "steps": [{ "name": "word", "node": "data/map@1", "inputs": { "a": 1 } }],
        "result": { "ok": true } });
    studio
        .save("workflows/v1/inner/inner.json", &inner.to_string())
        .await;
    studio
        .save("workflows/v1/both/both.json", &call("workflows/inner@1"))
        .await;
    studio.save(PAY, &workflow("pay", "wrong")).await;
    assert_eq!(studio.get("/publish").await["problems"], json!([]));
    studio
        .save("workflows/v1/both/both.json", &call("workflows/nobody@1"))
        .await;
    let (status, why) = studio.publish(json!({})).await;
    assert_eq!((status, &why["error"]), (409, &json!("not_ready")), "{why}");
    assert_eq!(
        why["problems"][0]["file"], "workflows/v1/both/both.json",
        "{why}"
    );
    studio
        .save("workflows/v1/both/both.json", &call("workflows/inner@1"))
        .await;
    let (status, done) = studio.publish(json!({})).await;
    assert_eq!(status, 200, "{done}");

    // Back to the version before, by the same way.
    let ask = json!({ "workflow": "workflows/pay@1", "version": version });
    let (status, old) = studio.ask(Method::POST, "/history/restore", ask).await;
    assert_eq!(status, 200, "{old}");
    let body =
        json!({ "text": old["draft"]["text"], "base": old["hash"], "draft": old["draft"]["hash"] });
    let (status, said) = studio
        .ask(Method::PUT, &format!("/files/{PAY}"), body)
        .await;
    assert_eq!(status, 200, "{said}");
    let (status, done) = studio.publish(json!({})).await;
    assert_eq!(status, 200, "{done}");
    let live = shop.github.text("main", &in_repository(PAY)).unwrap();
    assert!(live.contains("paid") && !live.contains("wrong"), "{live}");
}

async fn without_a_repository_or_its_token_nothing_is_edited_and_it_says_why(on: Kind) {
    let shop = Shop::new(on, Value::Null).await;
    let studio = shop.studio("Ana").await;
    let can = studio.get("").await["can"].clone();
    assert_eq!([&can["edit"], &can["publish"]], [false, false]);
    for (method, path) in [
        (Method::GET, "/publish"),
        (Method::PUT, &format!("/files/{PAY}")),
    ] {
        let (status, why) = studio.ask(method, path, json!({ "text": "{}" })).await;
        assert_eq!((status, &why["error"]), (501, &json!("read_only")), "{why}");
        assert!(
            why["message"].as_str().unwrap().contains("\"git\""),
            "{why}"
        );
    }

    let shop = Shop::new(on, json!({})).await;
    shop.connect("github_pat_ended");
    let studio = shop.studio("Ana").await;
    let (status, why) = studio.save(PAY, &workflow("pay", "one")).await;
    assert_eq!(
        (status, &why["error"]),
        (422, &json!("git_not_connected")),
        "{why}"
    );
    let said = why.to_string();
    assert!(
        said.contains("refused the token") && !said.contains("github_pat_ended"),
        "{said}"
    );
}

async fn a_query_goes_in_the_commit_of_its_workflow(on: Kind) {
    let shop = Shop::new(on, json!({})).await;
    let studio = shop.studio("Ana").await;
    let file = "workflows/v1/orders/orders.json";
    let text = json!({ "name": "orders", "description": "Lists the orders.",
        "trigger": { "http": { "method": "GET", "path": "/orders", "auth": { "mode": "public" } } },
        "steps": [{ "name": "found", "node": "db/query@1", "inputs": { "query": "orders/all" } }],
        "result": "${found.rows}" })
    .to_string();
    let sql = "SELECT id FROM orders\n";
    let queries = json!({ "orders/all": { "text": sql } });
    let body = json!({ "text": text, "queries": queries });
    let path = format!("/files/{file}");
    let (status, said) = studio.ask(Method::PUT, &path, body.clone()).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(shop.branch("queries/orders/all.sql").as_deref(), Some(sql));

    // The app that runs has neither, and each is known here.
    let all = studio.get("/queries").await;
    assert_eq!(all["queries"][0]["name"], "orders/all", "{all}");
    let source = studio.get("/source/queries/orders/all.sql").await;
    assert_eq!(source["text"], sql);
    // The screen reads the access rules from it (BLOK-710).
    let project = studio.get("/source/blok.json").await;
    let saved = shop.branch("blok.json");
    assert!(
        saved.is_some() && project["text"].as_str() == saved.as_deref(),
        "{project}"
    );
    let ask = json!({ "file": file, "text": text });
    let (_, checked) = studio.ask(Method::POST, "/check", ask).await;
    assert_eq!(checked["ok"], true, "{checked}");
    let waiting = studio.get("/publish").await;
    assert_eq!(names(&waiting), ["queries/orders/all.sql", file]);
    let wrong = waiting["problems"].as_array().unwrap();
    assert!(wrong.iter().all(|p| p["severity"] != "error"), "{waiting}");

    // One that changed since it was opened stays as it is.
    let mut late = body;
    late["base"] = said["hash"].clone();
    let (status, why) = studio.ask(Method::PUT, &path, late.clone()).await;
    assert_eq!((status, &why["error"]), (409, &json!("query_changed")));
    let other = "SELECT id, total FROM orders\n";
    late["queries"]["orders/all"] = json!({ "text": other, "base": source["hash"] });
    let (status, said) = studio.ask(Method::PUT, &path, late).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(
        shop.branch("queries/orders/all.sql").as_deref(),
        Some(other)
    );
}

/// BLOK-697: who has a key of the app's own Studio asks too, and the model is told what the
/// repository has, also where the app that runs does not have it yet.
#[tokio::test(flavor = "multi_thread")]
async fn who_edits_through_git_asks_in_words() {
    for on in [Kind::GitHub, Kind::GitLab] {
        asks_in_words(on).await;
    }
}

async fn asks_in_words(on: Kind) {
    let shop = Shop::new(on, json!({})).await;
    let studio = shop.studio("Ana").await;
    let sql = "SELECT 'sql_value' AS id WHERE 1 = :shop\n";
    let mut body = json!({ "text": workflow("pay", "paid"),
        "queries": { "orders/all": { "text": sql } } });
    let (_, open) = studio
        .ask(Method::GET, &format!("/files/{PAY}"), Value::Null)
        .await;
    body["base"] = open["hash"].clone();
    let (status, said) = studio
        .ask(Method::PUT, &format!("/files/{PAY}"), body)
        .await;
    assert_eq!(status, 200, "{said}");

    let heard = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let model_hears = std::sync::Arc::clone(&heard);
    let answers = move |asked: String| async move {
        *model_hears.lock().unwrap() = asked;
        let made: Value = serde_json::from_str(&workflow("pay", "thanks")).unwrap();
        let call = json!({ "type": "tool_use", "id": "t1", "name": "propose",
            "input": { "workflow": made } });
        axum::Json(json!({ "stop_reason": "tool_use", "content": [call],
            "usage": { "input_tokens": 1, "output_tokens": 1 } }))
    };
    let door = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let model = format!("http://{}", door.local_addr().unwrap());
    let router = axum::Router::new().route("/v1/messages", axum::routing::post(answers));
    tokio::spawn(async move { axum::serve(door, router).await });

    let api = format!("{}/__blok/api/v1", studio.base);
    let account = json!({ "provider": "anthropic", "apiKey": "sk-of-ana-1", "apiBase": model });
    let kept = Client::new().put(format!("{api}/ai/key"));
    let kept = kept.bearer_auth(&studio.key).json(&account).send().await;
    let kept = kept.unwrap();
    assert_eq!(kept.status(), 200);
    let line = kept.headers()["set-cookie"].to_str().unwrap();
    let sealed = line.split(';').next().unwrap();
    let ask = Client::new().post(format!("{api}/ask"));
    let ask = ask.bearer_auth(&studio.key).header("cookie", sealed);
    let text = workflow("pay", "paid");
    let ask = ask.json(&json!({ "file": PAY, "text": text, "words": "say thanks" }));
    let answer = ask.send().await.unwrap();
    assert_eq!(answer.status(), 200);
    let answer: Value = answer.json().await.unwrap();
    assert_eq!(answer["problems"], json!([]), "{answer}");
    assert!(answer["definition"].to_string().contains("thanks"));
    let told = heard.lock().unwrap().clone();
    assert!(
        told.contains("orders/all") && told.contains("shop"),
        "{told}"
    );
    assert!(!told.contains("sql_value"), "{told}");
    let boss = shop.blokctl(&["studio", "keys", "add", "--name", "Boss", "--json"]);
    let boss = { boss }.output().unwrap();
    let boss: Value = serde_json::from_slice(&boss.stdout).unwrap();
    let record = Client::new().get(format!("{api}/audit"));
    let record = record.bearer_auth(boss["secret"].as_str().unwrap());
    let record = record.send().await.unwrap().text().await.unwrap();
    assert!(record.contains(&format!("/ask/{PAY}")), "{record}");
    let log = std::fs::read_to_string(shop.log()).unwrap();
    assert!(!log.contains("sk-of-ana-1") && !log.contains(sealed));
}

/// BLOK-612: a file Studio does not read is not lost by who does not know of it.
async fn a_file_that_is_too_large_is_left_as_it_is(on: Kind) {
    let shop = Shop::new(on, json!({})).await;
    let dense = format!("{{\"steps\":[{}{{}}]}}", "{\"a\":0},".repeat(170_000));
    let large = "workflows/v1/large/large.json";
    let at = in_repository(large);
    shop.github.edit("main", &[(&at, &dense)]);
    let studio = shop.studio("Ana").await;
    let refused = |(status, said): (u16, Value)| {
        assert_eq!(
            (status, &said["error"]),
            (422, &json!("file_too_large")),
            "{said}"
        );
    };

    refused(
        studio
            .ask(Method::GET, &format!("/files/{large}"), Value::Null)
            .await,
    );
    // A new file there would erase it, and a folder that goes would leave it behind.
    refused(
        studio
            .put(large, &workflow("large", "hi"), &Value::Null)
            .await,
    );
    let away = json!({ "action": "delete", "file": "workflows/v1/large", "force": true });
    refused(studio.ask(Method::POST, "/changes", away).await);
    // The rest of the project is edited as ever, and the commit leaves that one alone.
    let (status, said) = studio.save(PAY, &workflow("pay", "thanks")).await;
    assert_eq!(status, 200, "{said}");
    assert_eq!(shop.github.text(BRANCH, &at).unwrap().trim_end(), dense);
    assert_eq!(names(&studio.get("/publish").await), [PAY]);

    // Four that fit, each alone: together they are not checked, and nobody joins them unseen.
    let some = format!("{{\"steps\":[{}{{}}]}}", "{\"a\":0},".repeat(22_000));
    let many: Vec<String> = (0..4)
        .map(|n| in_repository(&format!("workflows/v1/m{n}/m{n}.json")))
        .collect();
    let many: Vec<(&str, &str)> = many.iter().map(|at| (at.as_str(), &*some)).collect();
    shop.github.edit(BRANCH, &many);
    tokio::time::sleep(Duration::from_secs(16)).await;
    let waiting = studio.get("/publish").await;
    assert_eq!(
        waiting["problems"][0]["code"], "too-many-changes",
        "{waiting}"
    );
    let (status, why) = studio.publish(json!({ "how": "merge" })).await;
    assert_eq!((status, &why["error"]), (409, &json!("not_ready")), "{why}");
}
