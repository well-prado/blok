//! BLOK-50: a replica killed with SIGKILL in the middle of durable runs. Two `blokctl serve
//! --workers` replicas share one Postgres; replica A runs three payments, each stopped at a
//! different point, when it is killed: inside a call to a payment provider that takes an
//! idempotency key, inside a call to one that takes none, and in the pause after both. Replica B,
//! running all along, must take the runs over once A's lease runs out and finish them, and every
//! outside effect must happen once: the keyed call may be sent again with the same key
//! (`ctx.stepKey`), the unkeyed one never (the `ctx.stepStarts` contract of `http/request@1`).
//! Run with `scripts/resilience/run.sh replica`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod resilience_common;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::HeaderMap;
use resilience_common::{Audit, Db, Pg, Replica, as_i64, client, now_ms, post};
use serde_json::{Value, json};

const PORTS: [u16; 2] = [3180, 3181];

/// One call the payment provider received.
#[derive(Debug, Clone)]
struct Call {
    path: &'static str,
    order: String,
    key: Option<String>,
    /// A key it had seen: the provider answers the first result and does nothing.
    repeat: bool,
    at_ms: u64,
}

#[derive(Default)]
struct Provider {
    calls: Mutex<Vec<Call>>,
    keys: Mutex<BTreeSet<String>>,
}

impl Provider {
    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    fn of(&self, order: &str, path: &str) -> Vec<Call> {
        self.calls()
            .into_iter()
            .filter(|c| c.order == order && c.path == path)
            .collect()
    }

    /// Effects actually made: calls that were not a repeat of a key.
    fn applied(&self, order: &str, path: &str) -> usize {
        self.of(order, path).iter().filter(|c| !c.repeat).count()
    }
}

async fn record(
    provider: &Provider,
    path: &'static str,
    headers: &HeaderMap,
    query: &BTreeMap<String, String>,
    body: &Value,
) -> axum::Json<Value> {
    let key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let repeat = key
        .as_ref()
        .is_some_and(|k| !provider.keys.lock().unwrap().insert(k.clone()));
    provider.calls.lock().unwrap().push(Call {
        path,
        order: body["order"].as_str().unwrap_or("?").to_owned(),
        key,
        repeat,
        at_ms: now_ms(),
    });
    let hold = query.get("hold").and_then(|h| h.parse().ok()).unwrap_or(0);
    if !repeat && hold > 0 {
        tokio::time::sleep(Duration::from_millis(hold)).await;
    }
    axum::Json(json!({ "ok": true }))
}

/// A payment provider on a free local port: `/capture` and `/notify` record every call and hold
/// the answer `hold` ms, so the caller can be killed while the call is in flight.
async fn provider() -> (Arc<Provider>, String) {
    use axum::routing::post;
    type Q = Query<BTreeMap<String, String>>;
    let state = Arc::new(Provider::default());
    let app = axum::Router::new()
        .route(
            "/capture",
            post(
                |State(p): State<Arc<Provider>>,
                 h: HeaderMap,
                 Query(q): Q,
                 b: axum::Json<Value>| async move {
                    record(&p, "capture", &h, &q, &b).await
                },
            ),
        )
        .route(
            "/notify",
            post(
                |State(p): State<Arc<Provider>>,
                 h: HeaderMap,
                 Query(q): Q,
                 b: axum::Json<Value>| async move {
                    record(&p, "notify", &h, &q, &b).await
                },
            ),
        )
        .with_state(Arc::clone(&state));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (state, base)
}

/// Polls until `ready` holds, for up to `secs`.
async fn until(secs: u64, mut ready: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if ready() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "about 1 minute: scripts/resilience/run.sh replica"]
async fn a_replica_killed_mid_run_is_taken_over_without_repeating_an_effect() {
    let pg = Pg::init("replica-kill");
    let db = Db::connect(&pg.url).await;
    db.create_charges().await;
    let dir = resilience_common::project("replica-kill", &[]).await;
    let (psp, base) = provider().await;
    let mut a = Replica::start(&dir, &pg.url, PORTS[0]).await;
    let b = Replica::start(&dir, &pg.url, PORTS[1]).await;

    let prefix = format!("psp-{}", now_ms());
    let (in_capture, in_notify, in_pause) = (
        format!("{prefix}-capture"),
        format!("{prefix}-notify"),
        format!("{prefix}-pause"),
    );
    let calls = start_runs(&a.base, &base, [&in_capture, &in_notify, &in_pause]);
    // Every run is where it should be: the capture held, the notice held, the pause started.
    let placed = until(60, || {
        !psp.of(&in_capture, "capture").is_empty()
            && !psp.of(&in_notify, "notify").is_empty()
            && !psp.of(&in_pause, "notify").is_empty()
    })
    .await;
    assert!(
        placed,
        "runs never got in place: {:?}\n{}",
        psp.calls(),
        a.log()
    );
    tokio::time::sleep(Duration::from_millis(500)).await;
    a.kill9();
    let killed_at = Instant::now();
    let killed_ms = now_ms();
    for call in calls {
        assert_eq!(call.await.unwrap().status, 0, "the killed replica answered");
    }

    let ended = "SELECT COUNT(*) AS n FROM blok_runs WHERE input_json LIKE $1 \
                 AND status IN ('completed', 'failed')";
    let mine = vec![json!(format!("%{prefix}%"))];
    let finished = db.wait_for(ended, &mine, 3, 120).await;
    let resumed_in = killed_at.elapsed();
    let audit = Audit::read(&db, "psp", &prefix).await;
    let statuses = run_statuses(&db, &prefix).await;
    // When B sent the held capture again: how long the run stood still after the kill.
    let retaken_after_ms = psp
        .of(&in_capture, "capture")
        .iter()
        .find(|c| c.repeat)
        .map(|c| c.at_ms.saturating_sub(killed_ms));
    println!(
        "RESULT replica-kill: runs=3 ended={finished} retaken_after_ms={retaken_after_ms:?} \
         all_ended_in={:.1}s statuses={statuses:?} \
         generations={:?} provider_calls={:?} charges={:?}",
        resumed_in.as_secs_f64(),
        audit.generations(),
        psp.calls(),
        audit.charges,
    );
    assert_eq!(finished, 3, "B did not finish A's runs:\n{}", b.log());
    check(
        &psp,
        &audit,
        &statuses,
        (&in_capture, &in_notify, &in_pause),
    );
    drop(b);
}

/// Starts the three runs on replica `a`: one held inside the keyed capture, one inside the
/// unkeyed notice, one that gets past both into a long pause.
fn start_runs(
    a: &str,
    base: &str,
    [in_capture, in_notify, in_pause]: [&String; 3],
) -> Vec<tokio::task::JoinHandle<resilience_common::Answer>> {
    let long = 120_000;
    let plans = [
        (&in_capture, long, 0, 1_000),
        (&in_notify, 0, long, 1_000),
        (&in_pause, 0, 0, 8_000),
    ];
    let mut calls = Vec::new();
    for (order, capture_hold, notify_hold, ms) in plans {
        let body = json!({
            "order": order, "ms": ms,
            "captureUrl": format!("{base}/capture"), "captureHold": capture_hold,
            "notifyUrl": format!("{base}/notify"), "notifyHold": notify_hold,
        });
        let url = format!("{a}/psp");
        calls.push(tokio::spawn(
            async move { post(&client(), &url, &body).await },
        ));
    }
    calls
}

/// `order -> (status, error code)` of every run of the prefix.
async fn run_statuses(db: &Db, prefix: &str) -> BTreeMap<String, (String, String)> {
    let rows = db
        .rows(
            "SELECT input_json, status, error_text, generation FROM blok_runs WHERE input_json LIKE $1",
            vec![json!(format!("%{prefix}%"))],
        )
        .await;
    rows.iter()
        .map(|row| {
            let input: Value =
                serde_json::from_str(row["input_json"].as_str().unwrap_or("null")).unwrap();
            let error = row["error_text"].as_str().unwrap_or("").to_owned();
            let code = serde_json::from_str::<Value>(&error)
                .ok()
                .and_then(|e| e["code"].as_str().map(str::to_owned))
                .unwrap_or(error);
            let status = format!(
                "{}/g{}",
                row["status"].as_str().unwrap_or("?"),
                as_i64(&row["generation"])
            );
            (
                input["body"]["order"].as_str().unwrap_or("?").to_owned(),
                (status, code),
            )
        })
        .collect()
}

fn check(
    psp: &Provider,
    audit: &Audit,
    statuses: &BTreeMap<String, (String, String)>,
    (in_capture, in_notify, in_pause): (&str, &str, &str),
) {
    assert!(
        audit.doubled().is_empty(),
        "database charges made twice: {:?}",
        audit.doubled()
    );
    // Killed inside the keyed capture: B sends it again with the same key, and the provider
    // makes it once; the run completes.
    let capture = psp.of(in_capture, "capture");
    assert_eq!(capture.len(), 2, "{capture:?}");
    assert_eq!(capture[0].key, capture[1].key);
    assert!(
        capture[0]
            .key
            .as_deref()
            .is_some_and(|k| k.ends_with(":capture")),
        "the key is not ctx.stepKey: {capture:?}"
    );
    assert_eq!(psp.applied(in_capture, "capture"), 1);
    assert_eq!(psp.of(in_capture, "notify").len(), 1);
    assert_eq!(statuses[in_capture].0, "completed/g2", "{statuses:?}");
    assert_eq!(
        (
            audit.charge(in_capture, "first"),
            audit.charge(in_capture, "second")
        ),
        (1, 1)
    );
    // Killed inside the unkeyed notice: B must not send it again (ctx.stepStarts is 2), so the
    // run fails with http_lost for a person to look at, and the second charge never happens.
    assert_eq!(
        psp.of(in_notify, "notify").len(),
        1,
        "an unkeyed call was sent twice"
    );
    assert_eq!(psp.applied(in_notify, "capture"), 1);
    assert_eq!(statuses[in_notify].0, "failed/g2", "{statuses:?}");
    assert!(statuses[in_notify].1.contains("http_lost"), "{statuses:?}");
    assert_eq!(
        (
            audit.charge(in_notify, "first"),
            audit.charge(in_notify, "second")
        ),
        (1, 0)
    );
    // Killed in the pause: both calls were journaled, so B sends neither again.
    assert_eq!(psp.of(in_pause, "capture").len(), 1);
    assert_eq!(psp.of(in_pause, "notify").len(), 1);
    assert_eq!(statuses[in_pause].0, "completed/g2", "{statuses:?}");
    assert_eq!(
        (
            audit.charge(in_pause, "first"),
            audit.charge(in_pause, "second")
        ),
        (1, 1)
    );
}
