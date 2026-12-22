//! CLOUD-37: chaos for durable runs. Three `blokctl serve --workers` replicas on one Postgres run
//! a mixed load at once — two charges around a durable 3 s timer, checkouts waiting for a signal,
//! and fan-outs that start child payment runs (`run/start@1`) and wait for them — while
//! one replica after another is killed with SIGKILL every few seconds and started again. Signals
//! go to whichever replica answers, retried with the same idempotency key. At the end every run
//! is completed, no run was made twice, every charge happened exactly once and every fan-out
//! holds the output of each child. Run with `scripts/resilience/run.sh chaos`
//! (`BLOK_RES_RUNS` runs of each kind, 60; `BLOK_RES_KILLS` kills, 8).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::time::Duration;

use resilience_common::{Audit, Db, Pg, Replica, client, now_ms, post, send, token};
use serde_json::{Value, json};

const PORTS: [u16; 3] = [3182, 3183, 3184];
const KIDS: usize = 3;

fn knob(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

#[tokio::test]
#[ignore = "a few minutes: scripts/resilience/run.sh chaos"]
async fn durable_runs_survive_replicas_killed_again_and_again() {
    let pg = Pg::init("chaos");
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let dir = resilience_common::project("chaos", &[]).await;
    let mut replicas = Vec::new();
    for port in PORTS {
        replicas.push(Replica::start(&dir, &pg.url, port).await);
    }
    let bases: Vec<String> = replicas.iter().map(|r| r.base.clone()).collect();
    let (runs, kills) = (knob("BLOK_RES_RUNS", 60), knob("BLOK_RES_KILLS", 8));
    let prefix = format!("chaos-{}", now_ms());
    // Every run starts before the first kill (each answers 202 at its first wait): a start retried
    // on another replica would be a second run of the same order, which the audit counts as doubled.
    let checkouts = start_all(&bases, &prefix, runs).await;
    let signals = tokio::spawn(signal_all(bases.clone(), checkouts));
    for kill in 0..kills {
        tokio::time::sleep(Duration::from_millis(2500)).await;
        let victim = kill % PORTS.len();
        replicas[victim].kill9();
        replicas[victim] = Replica::start(&dir, &pg.url, PORTS[victim]).await;
        println!(
            "chaos: killed and restarted replica {victim} ({}/{kills})",
            kill + 1
        );
    }
    let refused = signals.await.unwrap();
    assert!(refused.is_empty(), "signals never taken: {refused:?}");
    let timer = resilience_common::settle(&db, "timer", &prefix, 240).await;
    let pay = resilience_common::settle(&db, "pay", &prefix, 240).await;
    let checkout = resilience_common::settle(&db, "checkout", &prefix, 240).await;
    let fanout = resilience_common::settle(&db, "fanout", &prefix, 240).await;
    for (name, audit, want) in [
        ("timer", &timer, runs),
        ("pay", &pay, runs * KIDS),
        ("checkout", &checkout, runs),
        ("fanout", &fanout, runs),
    ] {
        println!(
            "RESULT chaos/{name}: runs={} statuses={:?} generations={:?} doubled={:?} errors={:?}",
            audit.runs.len(),
            audit.status_counts(),
            audit.generations(),
            audit.doubled(),
            audit.errors.iter().take(5).collect::<Vec<_>>(),
        );
        check(name, audit, want, name != "fanout");
    }
    fanouts_hold_their_children(&db, &prefix, runs).await;
}

/// Starts `runs` payments, checkouts and fan-outs over the replicas; the checkouts' run ids.
async fn start_all(bases: &[String], prefix: &str, runs: usize) -> Vec<(String, String)> {
    let mut tasks = Vec::new();
    for i in 0..runs {
        let base = bases[i % bases.len()].clone();
        let timer = json!({ "order": format!("{prefix}-timer-{i}") });
        let checkout = json!({ "order": format!("{prefix}-checkout-{i}") });
        let fan_order = format!("{prefix}-fan-{i}");
        let items: Vec<String> = (0..KIDS).map(|k| format!("{fan_order}-kid-{k}")).collect();
        let fanout = json!({ "order": fan_order, "items": items });
        tasks.push(tokio::spawn(async move {
            let started = [("timer", timer), ("checkout", checkout), ("fanout", fanout)]
                .into_iter()
                .map(|(path, body)| {
                    let url = format!("{base}/{path}");
                    async move { (body["order"].clone(), post(&client(), &url, &body).await) }
                });
            let mut out = Vec::new();
            for call in started {
                out.push(call.await);
            }
            out
        }));
    }
    let mut checkouts = Vec::new();
    for task in tasks {
        for (order, answer) in task.await.unwrap() {
            assert!(
                matches!(answer.status, 200 | 202),
                "{order}: {} {:?}",
                answer.status,
                answer.body
            );
            let order = order.as_str().unwrap().to_owned();
            if order.contains("-checkout-") {
                let run = answer.body["runId"].as_str().unwrap_or_default().to_owned();
                checkouts.push((order, run));
            }
        }
    }
    checkouts
}

/// Sends each checkout its `paid` signal while replicas die: on refusal or no answer, again on
/// the next replica with the same key. Returns the orders whose signal was never accepted, with the last answer.
async fn signal_all(bases: Vec<String>, checkouts: Vec<(String, String)>) -> Vec<String> {
    let bearer = format!("Bearer {}", token());
    let mut refused = Vec::new();
    for (i, (order, run)) in checkouts.into_iter().enumerate() {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let key = format!("psp-evt-{order}");
        let body = json!({ "ref": format!("{order}-paid") });
        let mut last = 0;
        for attempt in 0..40 {
            let base = &bases[(i + attempt) % bases.len()];
            let url = format!("{base}/__blok/api/runs/{run}/signals/paid");
            let headers = [
                ("authorization", bearer.as_str()),
                ("idempotency-key", key.as_str()),
            ];
            let answer = send(&client(), reqwest::Method::POST, &url, &headers, &body).await;
            last = answer.status;
            if last == 202 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        if last != 202 {
            refused.push(format!("{order} (last answer {last})"));
        }
    }
    refused
}

fn check(name: &str, audit: &Audit, want: usize, charges: bool) {
    assert_eq!(audit.runs.len(), want, "{name}: runs missing");
    assert!(
        audit.doubled_runs().is_empty(),
        "{name}: {:?}",
        audit.doubled_runs()
    );
    assert_eq!(
        audit.unfinished(),
        0,
        "{name}: not completed: {:?}",
        audit.errors
    );
    if charges {
        assert!(
            audit.doubled().is_empty(),
            "{name}: charged twice: {:?}",
            audit.doubled()
        );
        assert!(
            audit.lost_effects().is_empty(),
            "{name}: lost: {:?}",
            audit.lost_effects()
        );
    }
}

/// Every completed fan-out lists each of its children as completed, with the child's output.
async fn fanouts_hold_their_children(db: &Db, prefix: &str, runs: usize) {
    let rows = db
        .rows(
            "SELECT output_json FROM blok_runs WHERE input_json LIKE $1 \
             AND workflow_id LIKE '%/fanout@%' AND status = 'completed'",
            vec![json!(format!("%{prefix}-fan-%"))],
        )
        .await;
    assert_eq!(rows.len(), runs, "fan-outs not completed");
    for row in rows {
        let output: Value = serde_json::from_str(row["output_json"].as_str().unwrap()).unwrap();
        let kids = output["kids"].as_array().unwrap();
        assert_eq!(kids.len(), KIDS, "{output}");
        for kid in kids {
            assert_eq!(kid["status"], "completed", "{output}");
            assert_eq!(kid["output"]["second"], true, "{output}");
        }
    }
}
