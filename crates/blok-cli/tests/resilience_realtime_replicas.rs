//! BLOK-137: realtime rooms across replicas. Two `blokctl serve` replicas share one Postgres with
//! blok.json `"realtime": { "backplane": "postgres" }`: a message published on replica A reaches
//! an SSE subscriber of replica B, once, and a replica without the backplane keeps it to itself.
//! Needs `initdb`/`pg_ctl` on PATH, like the other resilience scenarios.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::path::Path;
use std::time::{Duration, Instant};

use resilience_common::{Pg, Replica, client, token};
use serde_json::{Value, json};

const PORTS: [u16; 2] = [3190, 3191];

fn set_backplane(dir: &Path, kind: &str) {
    let path = dir.join("blok.json");
    let mut manifest: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    manifest["realtime"] = json!({ "backplane": kind });
    std::fs::write(&path, serde_json::to_string_pretty(&manifest).unwrap()).unwrap();
}

/// An SSE subscription to `channel` on `base`, read as text as it comes.
struct Sse(reqwest::Response, String);

impl Sse {
    async fn open(base: &str, channel: &str) -> Self {
        let res = client()
            .get(format!(
                "{base}/__blok/realtime/sse/{channel}?token={}",
                token()
            ))
            .send()
            .await
            .unwrap();
        assert!(res.status().is_success(), "sse: {}", res.status());
        Self(res, String::new())
    }

    /// Everything received until `needle` shows up, or `None` after `secs`.
    async fn until(&mut self, needle: &str, secs: u64) -> Option<String> {
        let deadline = Instant::now() + Duration::from_secs(secs);
        while !self.1.contains(needle) {
            let left = deadline.checked_duration_since(Instant::now())?;
            match tokio::time::timeout(left, self.0.chunk()).await {
                Ok(Ok(Some(bytes))) => self.1.push_str(&String::from_utf8_lossy(&bytes)),
                _ => return None,
            }
        }
        Some(self.1.clone())
    }
}

async fn publish(base: &str, channel: &str, text: &str) -> Value {
    let res = client()
        .post(format!("{base}/__blok/realtime/publish/{channel}"))
        .bearer_auth(token())
        .json(&json!({ "event": "chat", "payload": { "text": text } }))
        .send()
        .await
        .unwrap();
    assert!(res.status().is_success(), "publish: {}", res.status());
    res.json().await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs initdb/pg_ctl; run with --ignored (CI resilience step)"]
async fn a_message_published_on_one_replica_reaches_the_other() {
    let pg = Pg::init("realtime");
    let dir = resilience_common::project("realtime", &[]).await;
    set_backplane(&dir, "postgres");
    let a = Replica::start(&dir, &pg.url, PORTS[0]).await;
    let b = Replica::start(&dir, &pg.url, PORTS[1]).await;
    // LISTEN starts right after boot; give both a moment to be on the channel.
    tokio::time::sleep(Duration::from_millis(500)).await;

    let mut on_b = Sse::open(&b.base, "lobby").await;
    let sent = publish(&a.base, "lobby", "hello-from-a").await;
    assert_eq!(sent["delivered"], 0, "nobody listens on A itself: {sent}");
    let seen = on_b.until("hello-from-a", 10).await;
    assert!(
        seen.is_some(),
        "B never got A's message:\n{}\n{}",
        a.log(),
        b.log()
    );

    let mut on_a = Sse::open(&a.base, "lobby").await;
    publish(&b.base, "lobby", "hello-from-b").await;
    assert!(
        on_a.until("hello-from-b", 10).await.is_some(),
        "A never got B's message"
    );
    let text = on_b.until("hello-from-b", 10).await.unwrap();
    assert_eq!(
        text.matches("hello-from-b").count(),
        1,
        "B heard its own message twice:\n{text}"
    );
    assert!(b.log().contains("LISTEN/NOTIFY"), "{}", b.log());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs initdb/pg_ctl; run with --ignored (CI resilience step)"]
async fn without_a_backplane_rooms_stay_on_their_replica() {
    let pg = Pg::init("realtime-local");
    let dir = resilience_common::project("realtime-local", &[]).await;
    let a = Replica::start(&dir, &pg.url, PORTS[0]).await;
    let b = Replica::start(&dir, &pg.url, PORTS[1]).await;
    let mut on_b = Sse::open(&b.base, "lobby").await;
    publish(&a.base, "lobby", "stays-on-a").await;
    assert_eq!(on_b.until("stays-on-a", 2).await, None);
}
