//! `jwt/revoke@1` against real `blokctl serve` processes: a revoked token stops signing in on the
//! replica that revoked it and, on Postgres, on the other one too, whose cache already held it.
//! The Postgres scenario needs `initdb`/`pg_ctl` on PATH, like the resilience ones.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::path::{Path, PathBuf};
use std::time::Duration;

use resilience_common::{Pg, Replica, SECRET, client, now_ms};
use serde_json::{Value, json};

const PORTS: [u16; 3] = [3194, 3195, 3196];

fn workflow(dir: &Path, name: &str, method: &str, auth: bool, step: &Value) {
    let mut http =
        json!({ "method": method, "path": format!("/{name}"), "errors": { "invalid_input": 400 } });
    if auth {
        http["auth"] = json!({ "mode": "required" });
    }
    let wf = json!({
        "$schema": "../../../.blok/project-workflow.schema.json",
        "name": name, "version": "1.0.0",
        "trigger": { "http": http }, "steps": [step], "result": "${out}"
    });
    let folder = dir.join("workflows/v1").join(name);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join(format!("{name}.json")), wf.to_string()).unwrap();
}

async fn app(label: &str) -> PathBuf {
    let dir = resilience_common::project(label, &[]).await;
    workflow(
        &dir,
        "me",
        "GET",
        true,
        &json!({ "name": "out", "node": "time/now@1", "inputs": {} }),
    );
    let inputs = json!({ "jwtId": "${request.body.jwtId}", "token": "${request.body.token}" });
    workflow(
        &dir,
        "revoke",
        "POST",
        false,
        &json!({ "name": "out", "node": "jwt/revoke@1", "inputs": inputs }),
    );
    dir
}

fn token(claims: &Value) -> String {
    let mut all = json!({ "sub": "ada", "exp": now_ms() / 1000 + 600 });
    let extra = claims.as_object().unwrap().clone();
    all.as_object_mut().unwrap().extend(extra);
    blok_http::sign_jwt_hs256(SECRET.as_bytes(), &all)
}

async fn status(on: &Replica, token: &str) -> u16 {
    let url = format!("{}/me", on.base);
    let res = client().get(url).bearer_auth(token).send().await.unwrap();
    res.status().as_u16()
}

/// A page that follows a channel with `token`.
async fn follow(on: &Replica, token: &str) -> reqwest::Response {
    let url = format!("{}/__blok/realtime/sse/lobby?token={token}", on.base);
    let res = client().get(url).send().await.unwrap();
    assert!(res.status().is_success(), "sse: {}", res.status());
    res
}

/// Whether the stream ends within 10 seconds, whatever comes before.
async fn ends(stream: &mut reqwest::Response) -> bool {
    let whole = async { while let Ok(Some(_)) = stream.chunk().await {} };
    tokio::time::timeout(Duration::from_secs(10), whole)
        .await
        .is_ok()
}

async fn revoke(on: &Replica, body: Value) {
    let url = format!("{}/revoke", on.base);
    let res = client().post(url).json(&body).send().await.unwrap();
    let (code, text) = (res.status(), res.text().await.unwrap());
    assert!(code.is_success(), "revoke: {code} {text}\n{}", on.log());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_revoked_token_signs_no_one_in() {
    let dir = app("revoke-sqlite").await;
    let dsn = format!("sqlite://{}?mode=rwc", dir.join("app.sqlite").display());
    let a = Replica::start(&dir, &dsn, PORTS[0]).await;
    let (by_id, whole, kept) = (
        token(&json!({ "jti": "t1" })),
        token(&json!({ "kind": "api_token" })),
        token(&json!({ "jti": "t2" })),
    );
    for t in [&by_id, &whole, &kept] {
        assert_eq!(status(&a, t).await, 200, "{}", a.log());
    }
    let mut open = follow(&a, &whole).await;
    revoke(&a, json!({ "jwtId": "t1", "token": null })).await;
    revoke(&a, json!({ "jwtId": null, "token": whole })).await;
    assert!(ends(&mut open).await, "{}", a.log());
    assert_eq!(status(&a, &by_id).await, 401);
    assert_eq!(status(&a, &whole).await, 401);
    assert_eq!(status(&a, &kept).await, 200);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs initdb/pg_ctl; run with --ignored (CI resilience step)"]
async fn the_other_replica_refuses_it_too() {
    let pg = Pg::init("revoke");
    let dir = app("revoke-pg").await;
    let a = Replica::start(&dir, &pg.url, PORTS[1]).await;
    let b = Replica::start(&dir, &pg.url, PORTS[2]).await;
    let t = token(&json!({ "jti": "t1" }));
    // Twice: the second answer comes from B's cache.
    assert_eq!(status(&b, &t).await, 200, "{}", b.log());
    assert_eq!(status(&b, &t).await, 200);
    let mut open = follow(&b, &t).await;
    revoke(&a, json!({ "jwtId": "t1", "token": null })).await;
    assert!(ends(&mut open).await, "{}", b.log());
    assert_eq!(status(&a, &t).await, 401);
    let mut seen = 200;
    for _ in 0..50 {
        seen = status(&b, &t).await;
        if seen == 401 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(seen, 401, "{}", b.log());

    // A database that is down refuses with 503, never signing in nor telling the client to sign out.
    pg.stop("fast");
    assert_eq!(status(&b, &token(&json!({ "jti": "t9" }))).await, 503);
    pg.start();
}
