//! Resilience 1: Postgres restarted under load. Two `blokctl serve --workers` replicas take
//! a steady load of durable payments (charge, pause, charge) while their Postgres goes down and
//! comes back. Every run that started must finish, no charge may happen twice, and the replicas
//! must serve again without being restarted. Run with `scripts/resilience/run.sh postgres`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::time::Duration;

use resilience_common::{Audit, Db, Load, Pg, Replica, Shot, answer_counts, now_ms, percentile};
use serde_json::json;

/// How the outage is made and how long Postgres stays down.
struct Outage {
    label: &'static str,
    mode: &'static str,
    down_secs: u64,
}

/// A fast restart: Postgres closes every session and is back within seconds.
#[tokio::test]
#[ignore = "about 2 minutes: scripts/resilience/run.sh postgres"]
async fn postgres_restart_under_load_loses_and_doubles_nothing() {
    let secs = env_secs("BLOK_RES_OUTAGE_S", 5);
    scenario(Outage {
        label: "pg-restart",
        mode: "fast",
        down_secs: secs,
    })
    .await;
}

/// A crash (`-m immediate`) that keeps Postgres down past the 30 s run lease: the runs in
/// flight lose their lease and must be claimed again once the database is back.
#[tokio::test]
#[ignore = "about 4 minutes: scripts/resilience/run.sh postgres"]
async fn postgres_down_longer_than_the_run_lease_loses_and_doubles_nothing() {
    scenario(Outage {
        label: "pg-long-outage",
        mode: "immediate",
        down_secs: env_secs("BLOK_RES_LONG_OUTAGE_S", 40),
    })
    .await;
}

fn env_secs(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

async fn scenario(outage: Outage) {
    let pg = Pg::init(outage.label);
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let dir = resilience_common::project(outage.label, &[]).await;
    let mut a = Replica::start(&dir, &pg.url, 3170).await;
    let mut b = Replica::start(&dir, &pg.url, 3171).await;
    let pids = (a.pid(), b.pid());
    let prefix = format!("{}-{}", outage.label, now_ms());
    let bases = [a.base.clone(), b.base.clone()];
    let body = json!({ "ms": 300, "hold": 0 });
    let load = Load::start(&bases, "/pay", &prefix, 12, &body);

    tokio::time::sleep(Duration::from_secs(10)).await;
    let down_ms = now_ms();
    pg.stop(outage.mode);
    tokio::time::sleep(Duration::from_secs(outage.down_secs)).await;
    pg.start();
    let up_ms = now_ms();
    tokio::time::sleep(Duration::from_secs(25)).await;
    let shots = load.finish().await;

    let audit = resilience_common::settle(&db, "pay", &prefix, 150).await;
    report(&outage, &shots, &audit, (down_ms, up_ms));
    assert!(
        a.alive() && b.alive(),
        "a replica died:\n{}\n{}",
        a.log(),
        b.log()
    );
    assert_eq!((a.pid(), b.pid()), pids, "a replica was restarted");
    check(&shots, &audit, up_ms);
    // The pool came back by itself: the same processes serve a new payment.
    let fresh = format!("{prefix}-after");
    let answer = resilience_common::post(
        &resilience_common::client(),
        &format!("{}/pay", a.base),
        &json!({ "order": fresh, "ms": 1, "hold": 0 }),
    )
    .await;
    assert_eq!(answer.status, 200, "{:?}\n{}", answer.body, a.log());
}

/// Nothing lost, nothing doubled, and every 200 backed by a completed run with both charges.
fn check(shots: &[Shot], audit: &Audit, up_ms: u64) {
    assert!(
        audit.doubled().is_empty(),
        "doubled charges: {:?}",
        audit.doubled()
    );
    assert!(
        audit.doubled_runs().is_empty(),
        "doubled runs: {:?}",
        audit.doubled_runs()
    );
    assert!(
        audit.orphans().is_empty(),
        "charges without a run: {:?}",
        audit.orphans()
    );
    assert!(
        audit.lost_effects().is_empty(),
        "completed without both charges: {:?}",
        audit.lost_effects()
    );
    assert_eq!(
        audit.unfinished(),
        0,
        "runs not completed: {:?}",
        audit.errors
    );
    for shot in shots.iter().filter(|s| s.answer.status == 200) {
        let runs = audit.runs.get(&shot.order);
        assert_eq!(
            runs.map(Vec::len),
            Some(1),
            "200 without one run: {}",
            shot.order
        );
    }
    // Ten seconds after Postgres is back, the pool has recovered: every call is a 200.
    let late: Vec<&Shot> = shots
        .iter()
        .filter(|s| s.sent_ms > up_ms + 10_000 && s.answer.status != 200)
        .collect();
    assert!(
        late.is_empty(),
        "errors 10 s after Postgres came back: {late:?}"
    );
    // Nothing hidden: a caller told the payment failed must not find it made.
    let hidden = hidden(shots, audit);
    assert!(
        hidden.is_empty(),
        "answered an error, yet the run completed and charged: {hidden:?}"
    );
}

/// Orders whose caller got an error while their run completed later, with both charges. A
/// `202 {"status": "retrying", "runId"}` is not hidden: it tells the caller the run goes on (ADR 0027).
fn hidden<'a>(shots: &'a [Shot], audit: &Audit) -> Vec<(&'a str, u16, String)> {
    let still_running = |s: &Shot| {
        s.answer.status == 202
            && s.answer.body["status"] == "retrying"
            && s.answer.body["runId"].is_string()
    };
    shots
        .iter()
        .filter(|s| s.answer.status != 200 && !still_running(s))
        .filter(|s| {
            audit
                .runs
                .get(&s.order)
                .is_some_and(|r| r.iter().any(|x| x == "completed"))
        })
        .map(|s| (s.order.as_str(), s.answer.status, s.answer.body.to_string()))
        .collect()
}

fn report(outage: &Outage, shots: &[Shot], audit: &Audit, (down_ms, up_ms): (u64, u64)) {
    let ok: Vec<f64> = shots
        .iter()
        .filter(|s| s.answer.status == 200)
        .map(|s| s.answer.ms)
        .collect();
    let first_ok_after = shots
        .iter()
        .find(|s| s.sent_ms >= up_ms && s.answer.status == 200)
        .map(|s| s.sent_ms.saturating_sub(up_ms));
    let in_outage = shots
        .iter()
        .filter(|s| s.sent_ms >= down_ms && s.sent_ms < up_ms)
        .count();
    let after_up: Vec<&Shot> = shots
        .iter()
        .filter(|s| s.sent_ms >= up_ms && s.answer.status != 200)
        .collect();
    println!(
        "RESULT {}: mode={} down={}s requests={} answers={:?} sent_during_outage={} \
         errors_sent_after_up={} first_200_after_up_ms={:?} hidden={} p50={:.0}ms p99={:.0}ms max={:.0}ms runs={:?} \
         doubled={} orphans={} lost_effects={} unfinished={} errors={:?}",
        outage.label,
        outage.mode,
        outage.down_secs,
        shots.len(),
        answer_counts(shots),
        in_outage,
        after_up.len(),
        first_ok_after,
        hidden(shots, audit).len(),
        percentile(&ok, 50.0),
        percentile(&ok, 99.0),
        percentile(&ok, 100.0),
        audit.status_counts(),
        audit.doubled().len(),
        audit.orphans().len(),
        audit.lost_effects().len(),
        audit.unfinished(),
        audit.errors.iter().take(5).collect::<Vec<_>>(),
    );
}
