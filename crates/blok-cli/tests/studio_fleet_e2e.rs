//! The numbers and log lines of an app with three processes, each keeping its own (`--backend
//! blok`, BLOK-456), read as one by a Studio apart from them and by one inside them. Real processes
//! on SQLite and, with `BLOK_TEST_POSTGRES_URL`, on Postgres; one of them is killed.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::panic)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use blok_engine::studio_access::random_hex;
use blok_engine::studio_asks::StudioAsks;
use blok_store_sql::{ScratchDatabase, SqlStore};
use reqwest::{Client, StatusCode, Url};
use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_blokctl");
const GREET: &str = r#"export default async function execute(input, ctx) {
  ctx.log.info("greeting", { name: input.name });
  return { said: input.name };
}
"#;

struct Process {
    child: Child,
    base: String,
}

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Shop {
    dir: PathBuf,
    dsn: String,
    scratch: Option<ScratchDatabase>,
}

fn write(path: &Path, value: &Value) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, value.to_string()).unwrap();
}

/// An app that keeps its own numbers and lines, and answers `POST /greet`.
fn project(dir: &Path) {
    let config = json!({
        "name": "shop", "version": "1.0.0", "runtimes": { "runtime.nodejs": { "enabled": true } },
        "observability": { "modules": ["metrics", "logging"], "metricsBackend": "blok", "loggingBackend": "blok" },
    });
    write(&dir.join("blok.json"), &config);
    let named = |field: &str| {
        json!({ "type": "object", "additionalProperties": false, "required": [field],
            "properties": { field: { "type": "string" } } })
    };
    let contract = json!({
        "id": "shop/greet@1", "name": "Greet", "runtime": "runtime.nodejs", "description": "Greets.",
        "input": named("name"), "output": named("said"), "errors": [], "effects": [],
    });
    let node = dir.join("nodes/v1/greet");
    write(&node.join("greet.contract.json"), &contract);
    std::fs::write(node.join("greet.mjs"), GREET).unwrap();
    let greet = json!({
        "name": "greet", "version": "1.0.0", "description": "Greets somebody.",
        "trigger": { "http": { "method": "POST", "path": "/greet", "body": named("name") } },
        "steps": [{ "name": "say", "node": "shop/greet@1", "inputs": { "name": "${request.body.name}" } }],
    });
    write(&dir.join("workflows/v1/greet/greet.json"), &greet);
}

impl Shop {
    async fn each() -> Vec<Self> {
        let dir = || {
            let name = format!("blok-fleet-{}", &random_hex().unwrap()[..12]);
            let dir = std::env::temp_dir().join(name);
            project(&dir);
            dir
        };
        let on_file = dir();
        let dsn = format!("sqlite://{}/app.sqlite?mode=rwc", on_file.display());
        let mut shops = vec![Self {
            dir: on_file,
            dsn,
            scratch: None,
        }];
        if let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") {
            let name = format!("fleet_{}", &random_hex().unwrap()[..12]);
            let scratch = ScratchDatabase::create(&url, &name).await.unwrap();
            shops.push(Self {
                dir: dir(),
                dsn: scratch.url().to_owned(),
                scratch: Some(scratch),
            });
        }
        shops
    }

    fn blokctl(&self, args: &[&str]) -> Command {
        let mut command = Command::new(BIN);
        command.current_dir(&self.dir).args(args);
        for name in ["BLOK_JWT_SECRET", "BLOK_JWT_JWKS_URL", "PORT"] {
            command.env_remove(name);
        }
        command.env("DATABASE_URL", &self.dsn);
        command
    }

    /// `args` as a process, with the folder it keeps its own things in.
    async fn start(&self, args: &[&str], keeps_in: &str) -> Process {
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port().to_string();
        drop(free);
        let log = std::fs::File::options()
            .create(true)
            .append(true)
            .open(self.dir.join("log"));
        let child = self
            .blokctl(args)
            .args(["--host", "127.0.0.1", "--port", &port])
            .env("BLOK_OBSERVABILITY_DIR", self.dir.join(keeps_in))
            .stdout(Stdio::null())
            .stderr(log.unwrap())
            .spawn()
            .unwrap();
        let base = format!("http://127.0.0.1:{port}");
        let process = Process { child, base };
        for _ in 0..300 {
            let ready = Client::new().get(format!("{}/ready", process.base));
            if ready.send().await.is_ok_and(|r| r.status().is_success()) {
                return process;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("{args:?} did not answer:\n{}", self.log());
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.dir.join("log")).unwrap_or_default()
    }

    fn key(&self) -> String {
        let can = "see,seeValues";
        let args = [
            "studio", "keys", "add", "--name", "Ana", "--can", can, "--json",
        ];
        let made = self.blokctl(&args).output().unwrap();
        let made: Value = serde_json::from_slice(&made.stdout).unwrap();
        made["secret"].as_str().unwrap().to_owned()
    }

    /// What time does to a process that died: it is no longer believed to be there.
    async fn forget_the_silent(&self, alerts: &Value) {
        let missing = alert(alerts, "Short").and_then(|(_, missing)| missing);
        let missing = missing.unwrap();
        let name = missing.split_once('(').unwrap().1.trim_end_matches(')');
        let store = SqlStore::connect(&self.dsn).await.unwrap();
        store.app_left(name).await.unwrap();
    }

    async fn done(self) {
        if let Some(scratch) = self.scratch {
            scratch.drop_database().await.unwrap();
        }
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// A Studio, and the key that opens it.
struct Reader<'a> {
    shop: &'a Shop,
    base: &'a str,
    key: &'a str,
}

impl Reader<'_> {
    async fn get(&self, path: &str, params: &[(&str, &str)]) -> (StatusCode, Value) {
        let url = format!("{}/__blok/api/{path}", self.base);
        let url = Url::parse_with_params(&url, params).unwrap();
        let answer = Client::new().get(url).bearer_auth(self.key).send();
        let answer = answer.await.unwrap();
        (answer.status(), answer.json().await.unwrap_or_default())
    }

    /// Asks until `ok` holds of the answer.
    async fn until(&self, path: &str, params: &[(&str, &str)], ok: impl Fn(&Value) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            let (status, got) = self.get(path, params).await;
            if status == StatusCode::OK && ok(&got) {
                return;
            }
            let log = self.shop.log();
            assert!(
                Instant::now() < deadline,
                "{path} {params:?}: {status} {got}\n{log}"
            );
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }

    /// All three answer: each greeted, and each scraped itself.
    async fn sees_three(&self) {
        let up = [("query", "sum(up)")];
        self.until("metrics/query", &up, |a| {
            a["data"]["result"][0]["value"][1] == "3"
        })
        .await;
        let lines = [("q", "greeting")];
        self.until("logs/search", &lines, |a| {
            a["lines"].as_array().is_some_and(|l| l.len() == 6)
        })
        .await;
        let (_, found) = self
            .get("logs/search", &[("q", "greeting"), ("limit", "4")])
            .await;
        let times: Vec<i64> = found["lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line["time"].as_i64().unwrap())
            .collect();
        assert_eq!(times.len(), 4);
        assert!(times.is_sorted_by(|a, b| a >= b), "{times:?}");
        assert_eq!(found["missing"], Value::Null);
        let count = [("q", "greeting"), ("by", "level")];
        let (_, counted) = self.get("logs/count", &count).await;
        let result = &counted["data"]["result"];
        assert_eq!(result[0]["metric"]["level"], "info", "{counted}");
        assert_eq!(result[0]["value"][1], "6", "{counted}");
        assert_eq!(result.as_array().unwrap().len(), 1);
    }

    /// One was killed, and the answer says so beside what the other two know.
    async fn misses_one(&self) {
        let lines = [("q", "greeting")];
        self.until("logs/search", &lines, |a| {
            a["missing"].as_array().is_some_and(|m| m.len() == 1)
        })
        .await;
        let asked = Instant::now();
        let (_, found) = self.get("logs/search", &lines).await;
        // Not waited for again.
        assert!(asked.elapsed() < Duration::from_secs(3));
        assert_eq!(found["missing"][0]["why"], "no_answer", "{found}");
        assert_eq!(found["lines"].as_array().unwrap().len(), 4, "{found}");
        let (_, up) = self.get("metrics/query", &[("query", "sum(up)")]).await;
        assert_eq!(up["data"]["result"][0]["value"][1], "2", "{up}");
        assert_eq!(up["missing"].as_array().unwrap().len(), 1, "{up}");
    }

    async fn refuses_what_is_wrong(&self) {
        let (status, body) = self.get("metrics/query", &[("query", "sum(")]).await;
        assert_eq!(
            (status, &body["errorType"]),
            (StatusCode::BAD_REQUEST, &json!("bad_data"))
        );
        let (status, _) = self.get("logs/search", &[("q", "nope:1")]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        // What a process answers about itself is on no port.
        let (status, _) = self
            .get("metrics/part", &[("query", "up"), ("at", "1")])
            .await;
        assert!(status.is_client_error());
    }
}

async fn greet(app: &Process) {
    for name in ["ana", "bia"] {
        let ask = Client::new().post(format!("{}/greet", app.base));
        let answer = ask.json(&json!({ "name": name })).send().await.unwrap();
        assert_eq!(answer.status(), StatusCode::OK);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn three_processes_are_read_as_one_and_a_dead_one_is_named() {
    for shop in Shop::each().await {
        let inside = shop.start(&["serve", "--workers", "--studio"], "a").await;
        // One without workers answers for what it keeps as well.
        let web = shop.start(&["serve"], "b").await;
        let third = shop.start(&["serve", "--workers"], "c").await;
        let apart = shop.start(&["studio", "serve"], "none").await;
        let key = shop.key();
        for app in [&inside, &web, &third] {
            greet(app).await;
        }
        let readers = [&inside, &apart].map(|studio| Reader {
            shop: &shop,
            base: &studio.base,
            key: &key,
        });
        for reader in &readers {
            reader.sees_three().await;
            reader.refuses_what_is_wrong().await;
        }
        drop(third);
        for reader in &readers {
            reader.misses_one().await;
        }
        drop((inside, web));
        let alone = Reader {
            shop: &shop,
            base: &apart.base,
            key: &key,
        };
        let (status, nobody) = alone.get("logs/search", &[]).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{nobody}");
        assert_eq!(nobody["errorType"], "app_did_not_answer");
        drop(apart);
        shop.done().await;
    }
}

/// Rules only three processes together can trip, and what is left of them without one.
fn with_rules(shop: &Shop) {
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(shop.dir.join("blok.json")).unwrap())
            .unwrap();
    let modules = config["observability"]["modules"].as_array_mut().unwrap();
    modules.push(json!("alerting"));
    write(&shop.dir.join("blok.json"), &config);
    let rules = json!({ "groups": [{ "name": "all", "interval": "1s", "rules": [
        { "alert": "Full", "expr": "sum(up) >= 3" },
        { "alert": "Short", "expr": "sum(up) < 3" },
    ] }] });
    write(&shop.dir.join("alerts/rules.json"), &rules);
}

/// The state of the alert `name`, and what its answer lacked.
fn alert(all: &Value, name: &str) -> Option<(String, Option<String>)> {
    let mut each = all["alerts"].as_array()?.iter();
    let one = each.find(|a| a["labels"]["alertname"] == name)?;
    let text = |v: &Value| v.as_str().map(str::to_owned);
    Some((text(&one["status"])?, text(&one["annotations"]["missing"])))
}

/// BLOK-555: one process evaluates the rules, over the numbers of all three.
#[tokio::test(flavor = "multi_thread")]
async fn an_alert_counts_every_process_and_says_who_was_missing() {
    for shop in Shop::each().await {
        with_rules(&shop);
        let rules = shop.start(&["serve", "--workers", "--studio"], "a").await;
        let web = shop.start(&["serve"], "b").await;
        let third = shop.start(&["serve", "--workers"], "c").await;
        let key = shop.key();
        let reader = Reader {
            shop: &shop,
            base: &rules.base,
            key: &key,
        };
        let is = |all: &Value, name: &str, want: &str| {
            alert(all, name).is_some_and(|(state, _)| state == want)
        };
        reader
            .until("alerts", &[], |all| {
                is(all, "Full", "firing") && !is(all, "Short", "firing")
            })
            .await;

        // Killed, it is still believed to be there: its silence ends no alert.
        drop(web);
        reader
            .until("alerts", &[], |all| {
                alert(all, "Short").is_some_and(|(state, missing)| {
                    state == "firing"
                        && missing.is_some_and(|who| who.starts_with("1 of the app's 3"))
                })
            })
            .await;
        let (_, all) = reader.get("alerts", &[]).await;
        assert!(is(&all, "Full", "firing"), "{all}");
        let said = "did not answer: 1 of the app's 3 processes";
        assert!(shop.log().contains(said), "{}", shop.log());

        // Stopped, it is gone, and the two that are left are the whole app.
        shop.forget_the_silent(&all).await;
        reader
            .until("alerts", &[], |all| {
                is(all, "Full", "resolved")
                    && alert(all, "Short") == Some(("firing".to_owned(), None))
            })
            .await;
        drop((rules, third));
        shop.done().await;
    }
}
