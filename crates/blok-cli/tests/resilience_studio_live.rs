//! BLOK-436 across replicas: two `blokctl serve` share one Postgres, and whoever follows a run on
//! one sees each step the other runs as it runs, comes back on either without a gap, and learns the
//! end of a run whose replica died. Needs `initdb`/`pg_ctl` on PATH.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::time::{Duration, Instant};

use resilience_common::{Db, Pg, Replica, client, post, token};
use serde_json::{Value, json};

const PORTS: [u16; 2] = [3192, 3193];

/// An event of `/__blok/api/v1/live`, with how long after the stream opened it came.
#[derive(Debug, Clone)]
struct Heard {
    id: String,
    name: String,
    data: Value,
    at: Instant,
}

impl Heard {
    fn short(&self) -> String {
        let text = |key: &str| self.data[key].as_str().unwrap_or("run").to_owned();
        format!("{} {}", text("path"), text("state"))
    }
}

struct Live(reqwest::Response, String);

impl Live {
    async fn open(replica: &Replica, query: &str, last: &str) -> Self {
        let url = format!("{}/__blok/api/v1/live?{query}", replica.base);
        let req = client().get(url).bearer_auth(token());
        let res = req.header("last-event-id", last).send().await.unwrap();
        assert!(res.status().is_success(), "{}", res.status());
        Self(res, String::new())
    }

    /// The next event, or `None` when the stream is over or says nothing for `secs`.
    async fn next(&mut self, secs: u64) -> Option<Heard> {
        loop {
            if let Some((event, rest)) = self.1.split_once("\n\n") {
                let field = |name: &str| {
                    let line = event.lines().find_map(|l| l.strip_prefix(name));
                    line.map(|value| value.trim().to_owned())
                };
                let heard = field("event:").map(|name| Heard {
                    id: field("id:").unwrap_or_default(),
                    name,
                    data: serde_json::from_str(&field("data:").unwrap()).unwrap(),
                    at: Instant::now(),
                });
                self.1 = rest.to_string();
                if heard.is_some() {
                    return heard;
                }
                continue;
            }
            match tokio::time::timeout(Duration::from_secs(secs), self.0.chunk()).await {
                Ok(Ok(Some(bytes))) => self.1.push_str(&String::from_utf8_lossy(&bytes)),
                _ => return None,
            }
        }
    }

    /// The news up to the first one that reads `last`.
    async fn until(&mut self, last: &str) -> Vec<Heard> {
        let mut all: Vec<Heard> = Vec::new();
        while all.last().is_none_or(|heard| heard.short() != last) {
            let heard = self.next(20).await;
            let heard = heard.unwrap_or_else(|| panic!("no {last} in {all:#?}"));
            if ["step", "state"].contains(&heard.name.as_str()) {
                all.push(heard);
            }
        }
        all
    }
}

fn shorts(all: &[Heard]) -> Vec<String> {
    all.iter().map(Heard::short).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs initdb/pg_ctl; run with --ignored (CI resilience step)"]
async fn a_run_of_one_replica_is_followed_on_the_other() {
    let pg = Pg::init("studio-live");
    let dir = resilience_common::project("studio-live", &[]).await;
    let a = Replica::start(&dir, &pg.url, PORTS[0]).await;
    let b = Replica::start(&dir, &pg.url, PORTS[1]).await;
    Db::connect(&pg.url).await.create_charges().await;
    tokio::time::sleep(Duration::from_millis(500)).await;

    let workflow = "workflow=workflows/timer@1";
    let mut on_b = Live::open(&b, workflow, "").await;
    assert_eq!(on_b.next(5).await.unwrap().name, "open");
    // `watch` crosses the database to reach A.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (http, url) = (client(), format!("{}/timer", a.base));
    let body = json!({ "order": "live-1" });
    let sent = Instant::now();
    let going = tokio::spawn(async move { post(&http, &url, &body).await });
    let before = on_b.until("run waiting").await;
    let expected = [
        "run running",
        "first running",
        "first succeeded",
        "run waiting",
    ];
    assert_eq!(shorts(&before), expected);
    println!(
        "the wait was seen {:?} after the request",
        before[3].at - sent
    );

    // The connection drops while the run sleeps; the other replica answers the browser's return.
    let last = before[3].id.clone();
    drop(on_b);
    tokio::time::sleep(Duration::from_secs(4)).await;
    for replica in [&a, &b] {
        let mut back = Live::open(replica, workflow, &last).await;
        let after = back.until("run succeeded").await;
        let expected = [
            "run running",
            "second running",
            "second succeeded",
            "run succeeded",
        ];
        assert_eq!(shorts(&after), expected, "{after:#?}");
    }
    assert_eq!(going.await.unwrap().status / 100, 2);

    // Followed by its id, the run comes whole and the stream ends.
    let run = before[0].data["runId"].as_str().unwrap();
    let mut whole = Live::open(&b, &format!("run={run}"), "").await;
    let first = whole.next(5).await.unwrap();
    assert_eq!(first.data["run"]["status"], "completed", "{first:?}");
    assert_eq!(whole.next(5).await.unwrap().name, "end");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs initdb/pg_ctl; run with --ignored (CI resilience step)"]
async fn a_run_whose_replica_dies_is_followed_to_its_end() {
    let pg = Pg::init("studio-live-kill");
    let dir = resilience_common::project("studio-live-kill", &[]).await;
    let mut a = Replica::start(&dir, &pg.url, PORTS[0]).await;
    let b = Replica::start(&dir, &pg.url, PORTS[1]).await;
    Db::connect(&pg.url).await.create_charges().await;
    let mut all = Live::open(&b, "workflow=workflows/timer@1", "").await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (http, url) = (client(), format!("{}/timer", a.base));
    tokio::spawn(async move { post(&http, &url, &json!({ "order": "live-2" })).await });
    let started = all.until("run waiting").await;
    let run = started[0].data["runId"].as_str().unwrap().to_owned();
    let mut one = Live::open(&b, &format!("run={run}"), "").await;
    a.kill9();
    let end = loop {
        let heard = one.next(60).await.expect("the run's end");
        if heard.name == "run" && heard.data["run"]["endedAtMs"].is_number() {
            break heard;
        }
    };
    assert_eq!(end.data["run"]["status"], "completed", "{end:?}");
    assert_eq!(one.next(5).await.unwrap().name, "end");
}
