//! BLOK-439: Studio's streams, schedules and dead letters, on a real database: what a move of a
//! group says it does is what it does.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use blok_domain::{StreamStart, Workflow};
use blok_engine::streams::{
    Append, Holder, append, claim, commit, join_group, record_failure, register,
};
use blok_engine::{
    Clock, ConcurrencyLeaseStore, DeadReason, DispatchItem, DispatchStore, Engine, EngineBuilder,
    FixedClock, RunJournal, SqlGateway, StudioMetadataStore, TraceStore,
};
use blok_server::BlokServerBuilder;
use blok_server::studio_api::v1::streams::Streams;
use blok_store_sql::SqlStore;
use blok_triggers::{CronJob, CronScheduler};
use serde_json::{Value, json};
use tower::ServiceExt;

const DAILY: &str = "workflows/daily@1";
const AUDIT: &str = "workflows/audit@1";
/// 2026-03-02, 15:00 in UTC and noon in Sao Paulo.
const NOON: u64 = 1_772_463_600_000;
const HOUR: u64 = 3_600_000;

struct Bench {
    app: Router,
    engine: Arc<Engine>,
    store: Arc<SqlStore>,
    clock: Arc<FixedClock>,
}

async fn bench() -> Bench {
    let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
    let clock = Arc::new(FixedClock::new(NOON));
    let now = json!([{ "name": "now", "node": "time/now@1", "inputs": {} }]);
    let workflows: Vec<(String, Workflow)> = [
        (
            DAILY,
            json!({ "cron": { "schedule": "0 9 * * *", "timezone": "America/Sao_Paulo" } }),
        ),
        (
            AUDIT,
            json!({ "stream": { "name": "orders", "group": "audit", "maxAttempts": 3 } }),
        ),
        (
            "workflows/quiet@1",
            json!({ "stream": { "name": "quiet", "group": "q", "partitions": 2 } }),
        ),
    ]
    .into_iter()
    .map(|(id, trigger)| {
        let workflow = json!({ "name": id, "trigger": trigger, "steps": now });
        (id.to_owned(), serde_json::from_value(workflow).unwrap())
    })
    .collect();
    let mut builder = EngineBuilder::new()
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>);
    for (id, workflow) in &workflows {
        builder = builder.workflow(id, workflow.clone());
    }
    let (engine, shapes) = builder.build().unwrap();
    let engine = Arc::new(engine);
    let app = BlokServerBuilder::new(Arc::clone(&engine), workflows, shapes)
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
        .metadata_store(Arc::clone(&store) as Arc<dyn StudioMetadataStore>)
        .dispatch_store(Arc::clone(&store) as Arc<dyn DispatchStore>)
        .streams(Streams {
            db: Arc::clone(&store) as Arc<dyn SqlGateway>,
            tier: Arc::new(|| None),
        })
        .build()
        .unwrap()
        .into_router();
    Bench {
        app,
        engine,
        store,
        clock,
    }
}

impl Bench {
    async fn call(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/__blok/api/v1/{path}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let answer = self.app.clone().oneshot(request).await.unwrap();
        let status = answer.status();
        let bytes = axum::body::to_bytes(answer.into_body(), 1 << 20).await;
        (status, serde_json::from_slice(&bytes.unwrap()).unwrap())
    }

    async fn get(&self, path: &str) -> Value {
        let (status, body) = self.call("GET", path, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body
    }

    /// Ten orders in one partition, one a second; `audit` ran four and failed on the fifth.
    async fn orders(&self) {
        let db = self.store.as_ref() as &dyn SqlGateway;
        register(db, "orders", 1, NOON).await.unwrap();
        let start = StreamStart::Earliest;
        join_group(db, ("orders", "audit"), 1, start, NOON)
            .await
            .unwrap();
        for i in 0..10 {
            let value = json!({ "order": i, "password": "hunter2" });
            let record = Append {
                stream: "orders",
                id: &format!("r{i}"),
                key: Some("ana"),
                partition: Some(0),
                value: &value,
                now_ms: NOON + i * 1_000,
            };
            append(db, &record).await.unwrap();
        }
        let held = Holder {
            stream: "orders",
            group: "audit",
            partition: 0,
            owner: "w1",
            replays: 0,
        };
        claim(db, &held, 30_000, NOON).await.unwrap().unwrap();
        assert!(commit(db, &held, 3, NOON).await.unwrap());
        let error = json!({ "code": "refused", "message": "No." });
        assert!(record_failure(db, &held, 1, &error, NOON).await.unwrap());
    }

    async fn audit(&self) -> Value {
        let found = self.get("streams").await;
        let streams = found["streams"].as_array().unwrap();
        let orders = streams.iter().find(|s| s["stream"] == "orders").unwrap();
        orders["groups"][0].clone()
    }

    async fn move_audit(&self, body: Value) -> (StatusCode, Value) {
        self.call("POST", "streams/orders/groups/audit/move", body)
            .await
    }
}

#[tokio::test]
async fn a_stream_shows_its_groups_and_its_records() {
    let bench = bench().await;
    bench.orders().await;

    let audit = bench.audit().await;
    assert_eq!(audit["workflow"], AUDIT);
    assert_eq!(audit["lag"], 6);
    assert_eq!(audit["deadStream"], "orders.dead");
    let part = &audit["partitions"][0];
    assert_eq!(
        (&part["nextOffset"], &part["head"]),
        (&json!(4), &json!(10))
    );
    assert_eq!(
        (&part["worker"], &part["attempts"]),
        (&json!("w1"), &json!(1))
    );
    assert_eq!(part["error"]["code"], "refused");
    assert_eq!(part["runId"], "stream:orders:audit:0:4");

    // Nobody wrote to it, and its reader never ran: it is still a stream of the app.
    let all = bench.get("streams").await;
    let quiet = &all["streams"][1];
    assert_eq!(
        (&quiet["stream"], &quiet["partitions"]),
        (&json!("quiet"), &json!(2))
    );
    assert_eq!(quiet["groups"][0]["workflow"], "workflows/quiet@1");

    let newest = bench.get("streams/orders/records?limit=2").await;
    let offsets = |body: &Value| -> Vec<u64> {
        let records = body["records"].as_array().unwrap();
        records
            .iter()
            .map(|r| r["offset"].as_u64().unwrap())
            .collect()
    };
    assert_eq!(offsets(&newest), [8, 9]);
    assert_eq!(newest["records"][0]["key"], "ana");
    assert_eq!(newest["records"][0]["value"]["order"], 8);
    assert!(!newest.to_string().contains("hunter2"), "{newest}");
    let from = bench
        .get("streams/orders/records?partition=0&from=3&limit=3")
        .await;
    assert_eq!(offsets(&from), [3, 4, 5]);
    let (status, _) = bench
        .call("GET", "streams/orders/records?from=3", json!({}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_move_says_first_what_it_runs_again() {
    let bench = bench().await;
    bench.orders().await;
    let second = at_second(NOON + 2_000);

    let (_, plan) = bench
        .move_audit(json!({ "to": { "time": second }, "dryRun": true }))
        .await;
    let expected = json!([{ "partition": 0, "from": 4, "to": 2, "again": 2, "skips": 0 }]);
    assert_eq!(plan["partitions"], expected, "{plan}");
    assert_eq!(plan["moved"], false);
    assert_eq!(bench.audit().await["lag"], 6, "a dry run moves nothing");

    let (status, done) = bench.move_audit(json!({ "to": { "time": second } })).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (&done["partitions"], &done["moved"]),
        (&expected, &json!(true))
    );
    let audit = bench.audit().await;
    assert_eq!(audit["lag"], 8);
    // The worker that held the partition lets it go, and the failure is of a record left behind.
    let part = &audit["partitions"][0];
    assert_eq!(
        (&part["worker"], &part["error"]),
        (&Value::Null, &Value::Null)
    );

    let (_, all) = bench.move_audit(json!({ "to": "earliest" })).await;
    assert_eq!((&all["again"], &all["skips"]), (&json!(2), &json!(0)));
    let (_, none) = bench.move_audit(json!({ "to": "latest" })).await;
    assert_eq!((&none["again"], &none["skips"]), (&json!(0), &json!(10)));
    assert_eq!(bench.audit().await["lag"], 0);
}

#[tokio::test]
async fn a_move_to_nowhere_is_refused() {
    let bench = bench().await;
    bench.orders().await;
    let past = bench.move_audit(json!({ "to": { "offset": 11 } })).await;
    assert_eq!(past.0, StatusCode::BAD_REQUEST);
    assert_eq!(past.1["error"], "offset_past_the_end");
    for body in [json!({}), json!({ "to": { "time": "yesterday" } })] {
        assert_eq!(bench.move_audit(body).await.0, StatusCode::BAD_REQUEST);
    }
    let path = "streams/orders/groups/nobody/move";
    let nobody = bench.call("POST", path, json!({ "to": "latest" })).await;
    assert_eq!(nobody.0, StatusCode::NOT_FOUND);
    assert_eq!(bench.audit().await["lag"], 6);
}

fn at_second(ms: u64) -> String {
    CronJob::parse("t", "* * * * *", None, None, 0)
        .unwrap()
        .local_time(ms)
}

#[tokio::test]
async fn a_schedule_says_when_it_runs_and_how_the_last_run_went() {
    let bench = bench().await;
    let first = bench.get("schedules?next=2").await;
    let daily = &first["schedules"][0];
    assert_eq!(
        (&daily["workflow"], &daily["started"]),
        (&json!(DAILY), &json!(false))
    );
    let times: Vec<&Value> = daily["next"].as_array().unwrap().iter().collect();
    assert_eq!(times[0]["at"], "2026-03-03T09:00:00-03:00");
    assert_eq!(times[0]["unixMs"], NOON + 21 * HOUR);
    assert_eq!(times[1]["at"], "2026-03-04T09:00:00-03:00");
    assert_eq!(
        (&daily["lastRun"], &daily["late"]),
        (&Value::Null, &Value::Null)
    );

    let zone = Some("America/Sao_Paulo");
    let job = CronJob::parse(DAILY, "0 9 * * *", zone, None, 60_000).unwrap();
    let crons = CronScheduler::new(
        Arc::clone(&bench.engine),
        Arc::clone(&bench.store) as Arc<dyn ConcurrencyLeaseStore>,
        Arc::clone(&bench.clock) as Arc<dyn Clock>,
        "w1",
        vec![job],
    )
    .with_marks(Arc::clone(&bench.store) as Arc<dyn StudioMetadataStore>);
    crons.tick(NOON).await.unwrap();
    // Tomorrow at 09:05 and nothing fired it: it is late.
    let tomorrow = NOON + 21 * HOUR;
    bench.clock.set_ms(tomorrow + 300_000);
    let late = bench.get("schedules").await;
    assert_eq!(late["schedules"][0]["late"]["unixMs"], tomorrow, "{late}");

    crons.tick(tomorrow + 300_000).await.unwrap();
    let after = bench.get("schedules").await;
    let daily = &after["schedules"][0];
    assert_eq!(daily["late"], Value::Null, "{after}");
    assert_eq!(daily["lastRun"]["status"], "completed");
    assert_eq!(
        daily["lastRun"]["id"],
        format!("cron:{DAILY}:{tomorrow}").as_str()
    );
    assert_eq!(after["schedules"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn dead_letters_of_every_queue_come_with_what_they_carried() {
    let bench = bench().await;
    let store = bench.store.as_ref();
    for (queue, id) in [("emails", "job_1"), ("invoices", "job_2")] {
        let item = DispatchItem {
            id: id.to_owned(),
            queue: queue.to_owned(),
            payload: json!({ "to": "ana", "password": "hunter2" }),
            created_at_ms: NOON,
            ..DispatchItem::default()
        };
        store.enqueue(&item).await.unwrap();
        store.claim_ranked(queue, "w1", 1_000, NOON).await.unwrap();
        let (why, error) = (DeadReason::AttemptsExhausted, json!({ "code": "down" }));
        assert!(
            store
                .dead_letter(id, "w1", why, &error, NOON)
                .await
                .unwrap()
        );
    }
    let dead = bench.get("dead-letters").await;
    let rows = dead["dead"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    let one = rows.iter().find(|r| r["queue"] == "emails").unwrap();
    assert_eq!(
        (&one["runId"], &one["payload"]["to"]),
        (&json!("job:job_1"), &json!("ana"))
    );
    assert!(!dead.to_string().contains("hunter2"), "{dead}");
    let one = bench.get("queues/invoices/dead").await;
    assert_eq!(one["dead"].as_array().unwrap().len(), 1);
}
