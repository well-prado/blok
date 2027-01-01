//! Reusable Liskov Substitution Principle (LSP) Store Conformance & Crash-Replay Chaos Suite.
//!
//! Every persistence adapter (`MemoryStore`, `SqlStore` over SQLite/Postgres) MUST pass
//! this exact same suite without behavioral divergence.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    clippy::cognitive_complexity
)]

mod cancel;
mod failures;
mod forget;
mod search;
mod timeout;

pub use cancel::assert_runs_can_be_cancelled;
pub use failures::assert_failed_runs_start_the_workflows_that_hear;
use forget::{
    assert_a_child_keeps_its_output_for_its_parent,
    assert_a_failed_run_forgets_unless_it_is_started_again, assert_a_keyed_run_keeps_its_answer,
    assert_a_resumed_run_forgets_what_came_before, assert_an_ended_run_forgets_what_it_answered,
};
pub use search::assert_run_search_conformance;
pub use timeout::assert_runs_have_a_timeout;

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{
    BlokError, CODE_LEASE_LOST, CODE_WORKFLOW_SUSPENDED, DB_READ, Entry, JsonSchema, NodeContract,
    OnTimeout, OrderedInputs, Span, Step, UnitKind, WaitEntry, WaitSpec, Workflow,
};
use blok_engine::{
    CODE_RUN_KEY_BUSY, CODE_RUN_RETRYING, CallOptions, Clock, ConcurrencyLeaseStore, DeadReason,
    DispatchItem, DispatchStatus, DispatchStore, EngineBuilder, FAILED_FOR_GOOD, Fence, FixedClock,
    HttpCall, HttpClient, HttpFault, HttpReply, IdempotencyStore, MetadataRecord, Next,
    NodeContext, NodeHandler, RUN_LEASE_MS, RetryOf, RunEvent, RunEventKind, RunJournal, RunLease,
    RunRecord, RunStatus, SignalTarget, StepCall, StepFailure, StepLayer, StepOutcome, StepValues,
    StudioMetadataStore, TraceQuery, TraceRun, TraceSpan, TraceStore,
};
use serde_json::{Value, json};

/// Runs the complete 6-trait LSP conformance suite against any store implementation.
pub async fn assert_all_store_traits_conformance<S>(store: &S)
where
    S: RunJournal
        + IdempotencyStore
        + ConcurrencyLeaseStore
        + DispatchStore
        + TraceStore
        + StudioMetadataStore,
{
    assert_run_journal_conformance(store).await;
    assert_idempotency_conformance(store).await;
    assert_lease_conformance(store).await;
    assert_dispatch_conformance(store).await;
    assert_queue_model_2_conformance(store).await;
    assert_claim_many_conformance(store).await;
    assert_waiting_jobs_conformance(store).await;
    assert_trace_conformance(store).await;
    assert_metadata_conformance(store).await;
}

/// Port 1/6: `RunJournal` lifecycle, step memoization, undo audit order, and wakeup claims.
pub async fn assert_run_journal_conformance<S: RunJournal>(store: &S) {
    let run = RunRecord {
        run_id: "run_j1".to_owned(),
        workflow_id: "workflows/order@1".to_owned(),
        plan_hash: None,
        status: RunStatus::Running,
        input: json!({ "orderId": "ord_1" }),
        auth: None,
        output: None,
        error: None,
        wakeup_step_key: None,
        wakeup_at_ms: None,
        run_key: None,
        parent_run_id: None,
        abandoned: None,
        retry_of: Some(RetryOf {
            run_id: "run_j0".to_owned(),
            by: Some("ops_1".to_owned()),
        }),
        cancel: None,
        waited_ms: 0,
        created_at_ms: 1_000,
        updated_at_ms: 1_000,
        lease: RunLease {
            owner: Some("caller".to_owned()),
            generation: 1,
            attempt: 1,
            lease_until_ms: Some(31_000),
            next_at_ms: Some(2_000),
        },
        facts: blok_engine::RunFacts::default(),
    };
    assert_eq!(store.start_run(&run).await.unwrap(), run.lease);
    let loaded = store.get_run("run_j1").await.unwrap().unwrap();
    assert_eq!(loaded.status, RunStatus::Running);
    assert_eq!(loaded.input, json!({ "orderId": "ord_1" }));
    assert_eq!(loaded.lease, run.lease);
    assert_eq!(loaded.retry_of, run.retry_of);
    // The caller holds its run: no worker claims it, and a resume does not take the lease.
    assert_eq!(
        store.claim_runs("w1", 2_000, 30_000, 10).await.unwrap(),
        vec![]
    );
    let resumed = RunRecord {
        updated_at_ms: 1_500,
        lease: RunLease {
            owner: Some("someone".to_owned()),
            ..run.lease.clone()
        },
        ..run.clone()
    };
    let held = store.start_run(&resumed).await.unwrap();
    assert_eq!(
        (held.owner.as_deref(), held.generation),
        (Some("caller"), 1)
    );
    let g1 = fence(1);
    // An open run keeps the input its resume replays (ADR 0030 addendum).
    let hidden = json!({ "orderId": "[REDACTED]" });
    store
        .redact_finished_input("run_j1", &hidden)
        .await
        .unwrap();
    let open = store.get_run("run_j1").await.unwrap().unwrap();
    assert_eq!(open.input, json!({ "orderId": "ord_1" }));

    assert_eq!(store.get_step("run_j1", "charge").await.unwrap(), None);
    store
        .save_step(&g1, "charge", &json!({ "tx": "tx_1" }))
        .await
        .unwrap();
    // First write wins: a second execution's output for the same step is dropped.
    store
        .save_step(&g1, "charge", &json!({ "tx": "tx_2" }))
        .await
        .unwrap();
    assert_eq!(
        store.get_step("run_j1", "charge").await.unwrap(),
        Some(json!({ "tx": "tx_1" }))
    );

    store
        .record_undo(&g1, "reserve", &json!({ "id": "res_1" }))
        .await
        .unwrap();
    store
        .record_undo(&g1, "charge", &json!({ "id": "tx_1" }))
        .await
        .unwrap();
    // Duplicate undo recording for same step is idempotent during replay
    store
        .record_undo(&g1, "charge", &json!({ "id": "tx_1" }))
        .await
        .unwrap();
    let undos = store.list_undos("run_j1").await.unwrap();
    assert_eq!(undos.len(), 2);
    assert_eq!(undos[0].step_key, "reserve");
    assert_eq!(undos[1].step_key, "charge");

    store
        .schedule_wakeup(&g1, "__wait:1", Some(5_000), 1_500, &[])
        .await
        .unwrap();
    let waiting = store.get_run("run_j1").await.unwrap().unwrap();
    assert_eq!(waiting.status, RunStatus::Waiting);
    assert_eq!(waiting.wakeup_at_ms, Some(5_000));
    let released = RunLease {
        generation: 1,
        next_at_ms: Some(5_000),
        ..RunLease::default()
    };
    assert_eq!(waiting.lease, released, "a suspension releases the lease");
    assert_claims_follow_the_lease(store).await;
    let g3 = fence(3);
    assert_events_are_fenced_and_kept(store, &g3).await;

    // A batch keeps each key's first output, as separate writes do.
    let batch = [("a", json!(1)), ("b", json!(2)), ("a", json!(3))];
    let batch: Vec<(String, Value)> = batch.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
    store.save_steps(&g3, &batch).await.unwrap();
    assert_eq!(store.get_step("run_j1", "a").await.unwrap(), Some(json!(1)));
    assert_eq!(store.get_step("run_j1", "b").await.unwrap(), Some(json!(2)));

    // A store may answer none of them, but what it answers is what `get_step` does.
    for (key, output) in store.finished_steps("run_j1", 1 << 20).await.unwrap() {
        let one = store.get_step("run_j1", &key).await.unwrap();
        assert_eq!(one, Some(output), "{key}");
    }

    // A failure that stands comes whatever the limit, and goes with an end that failed.
    let failed = format!("pay{FAILED_FOR_GOOD}");
    let error = json!({ "code": "refused" });
    store.save_step(&g3, &failed, &error).await.unwrap();
    let known = store.finished_steps("run_j1", 0).await.unwrap();
    assert_eq!(known, [(failed.clone(), error)]);
    let ended = store.complete_run(&g3, RunStatus::Failed, None, Some("refused"), 6_400);
    ended.await.unwrap();
    assert_eq!(store.get_step("run_j1", &failed).await.unwrap(), None);
    assert_eq!(store.get_step("run_j1", "a").await.unwrap(), Some(json!(1)));

    store
        .complete_run_with_steps(
            &g3,
            &[("last".to_owned(), json!({ "n": 1 }))],
            RunStatus::Completed,
            Some(&json!({ "done": true })),
            None,
            6_500,
        )
        .await
        .unwrap();
    assert_eq!(
        store.get_step("run_j1", "last").await.unwrap(),
        Some(json!({ "n": 1 }))
    );
    let done = store.get_run("run_j1").await.unwrap().unwrap();
    assert_eq!(done.status, RunStatus::Completed);
    assert_eq!(done.output, Some(json!({ "done": true })));
    // An ended run's input can lose its secrets.
    store
        .redact_finished_input("run_j1", &hidden)
        .await
        .unwrap();
    let done = store.get_run("run_j1").await.unwrap().unwrap();
    assert_eq!(done.input, hidden);

    // A long `each` of effect-free steps: past what one SQL statement may bind (~32k values).
    let many: Vec<(String, Value)> = (0..33_000)
        .map(|i| (format!("each[{i}]"), json!(i)))
        .collect();
    store.save_steps(&g3, &many[..17_000]).await.unwrap();
    store
        .complete_run_with_steps(
            &g3,
            &many[17_000..],
            RunStatus::Completed,
            None,
            None,
            7_000,
        )
        .await
        .unwrap();
    for i in [0, 999, 1_000, 16_999, 17_000, 32_999] {
        let key = format!("each[{i}]");
        assert_eq!(
            store.get_step("run_j1", &key).await.unwrap(),
            Some(json!(i))
        );
    }
}

fn fence(generation: u64) -> Fence {
    Fence {
        run_id: "run_j1".to_owned(),
        generation,
    }
}

fn assert_lease_lost(result: Result<(), BlokError>) {
    assert_eq!(result.map_err(|e| e.code), Err(CODE_LEASE_LOST.to_owned()));
}

fn event(generation: u64, step_key: &str, kind: RunEventKind, at_ms: u64) -> RunEvent {
    RunEvent {
        run_id: "run_j1".to_owned(),
        generation,
        step_key: step_key.to_owned(),
        kind,
        at_ms,
        detail: None,
    }
}

/// ADR 0022: a claim takes due runs whose lease is free, and a live holder keeps its run.
async fn assert_claims_follow_the_lease<S: RunJournal>(store: &S) {
    assert_eq!(
        store.claim_runs("w1", 4_999, 30_000, 10).await.unwrap(),
        vec![]
    );
    let due = store.claim_runs("w1", 5_000, 30_000, 10).await.unwrap();
    assert_eq!(due.len(), 1);
    assert_eq!(due[0].run_id, "run_j1");
    assert_eq!(due[0].status, RunStatus::Running);
    assert_eq!(due[0].wakeup_step_key.as_deref(), Some("__wait:1"));
    let lease = &due[0].lease;
    assert_eq!(lease.owner.as_deref(), Some("w1"));
    assert_eq!((lease.generation, lease.attempt), (2, 1));
    assert_eq!(lease.lease_until_ms, Some(35_000));
    // The retry if this attempt dies without a write: 2 s × random(0.5..1) after the claim.
    let retry = lease.next_at_ms.unwrap();
    assert!((6_000..7_000).contains(&retry), "retry at {retry}");
    assert_eq!(
        store.claim_runs("w2", 6_000, 30_000, 10).await.unwrap(),
        vec![]
    );

    assert!(!store.renew_lease(&fence(1), 70_000).await.unwrap());
    assert!(store.renew_lease(&fence(2), 70_000).await.unwrap());
    assert_eq!(
        store.claim_runs("w2", 40_000, 30_000, 10).await.unwrap(),
        vec![]
    );
    // Its holder stopped renewing: the run is claimed again, by the next generation.
    let again = store.claim_runs("w2", 70_000, 30_000, 10).await.unwrap();
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].lease.owner.as_deref(), Some("w2"));
    assert_eq!((again[0].lease.generation, again[0].lease.attempt), (3, 2));

    // The claim fenced off generation 2: none of its writes lands.
    let g2 = fence(2);
    assert_lease_lost(store.save_step(&g2, "late", &json!(1)).await);
    assert_eq!(store.get_step("run_j1", "late").await.unwrap(), None);
    assert_lease_lost(store.record_undo(&g2, "late", &json!(1)).await);
    assert_lease_lost(
        store
            .schedule_wakeup(&g2, "__wait:2", None, 70_001, &[])
            .await,
    );
    assert_lease_lost(
        store
            .append_event(&event(2, "late", RunEventKind::Started, 70_001))
            .await,
    );
    let end = store
        .complete_run(&g2, RunStatus::Failed, None, Some("stale"), 70_001)
        .await;
    assert_lease_lost(end);
    assert!(!store.renew_lease(&g2, 99_000).await.unwrap());
    let run = store.get_run("run_j1").await.unwrap().unwrap();
    assert_eq!((run.status, run.lease.generation), (RunStatus::Running, 3));
}

/// ADR 0022: events are insert-or-ignore, and a stored step reads back as `succeeded`.
async fn assert_events_are_fenced_and_kept<S: RunJournal>(store: &S, g3: &Fence) {
    let started = event(3, "pay", RunEventKind::Started, 70_100);
    store.append_event(&started).await.unwrap();
    store.append_event(&started).await.unwrap();
    store
        .save_step(g3, "pay", &json!({ "ok": true }))
        .await
        .unwrap();
    let failed = RunEvent {
        detail: Some("card_declined".to_owned()),
        ..event(3, "refund", RunEventKind::Failed, 70_200)
    };
    // All in one millisecond, as a node that refuses at once: still in the order they came.
    let quick = [
        event(3, "refund", RunEventKind::Started, 70_200),
        failed,
        event(3, "refund", RunEventKind::UndoStarted, 70_200),
        event(3, "refund", RunEventKind::UndoFinished, 70_200),
    ];
    for one in &quick {
        store.append_event(one).await.unwrap();
    }
    let events = store.list_events("run_j1").await.unwrap();
    let of = |key: &str| -> Vec<(u64, RunEventKind)> {
        events
            .iter()
            .filter(|e| e.step_key == key)
            .map(|e| (e.generation, e.kind))
            .collect()
    };
    assert_eq!(
        of("pay"),
        vec![(3, RunEventKind::Started), (3, RunEventKind::Succeeded)]
    );
    assert_eq!(of("charge"), vec![(1, RunEventKind::Succeeded)]);
    assert_eq!(of("late"), vec![]);
    assert_eq!(of("refund"), quick.map(|e| (e.generation, e.kind)));
    let refused = events.iter().find(|e| e.kind == RunEventKind::Failed);
    assert_eq!(refused.unwrap().detail.as_deref(), Some("card_declined"));
}

/// Port 2/6: `IdempotencyStore` enforces `S9 §8` (`runtime_kind` isolation) and TTL expiry.
pub async fn assert_idempotency_conformance<S: IdempotencyStore>(store: &S) {
    store
        .set(
            "workflows/pay@1",
            "charge",
            "native",
            "idem_42",
            &json!({ "from": "native" }),
            Some(1_000),
            10_000,
        )
        .await
        .unwrap();
    store
        .set(
            "workflows/pay@1",
            "charge",
            "runtime.wasi",
            "idem_42",
            &json!({ "from": "wasi" }),
            None,
            10_000,
        )
        .await
        .unwrap();

    // Same (workflow, step, key), different runtime_kind -> MUST NOT collide!
    assert_eq!(
        store
            .get("workflows/pay@1", "charge", "native", "idem_42", 10_500)
            .await
            .unwrap(),
        Some(json!({ "from": "native" }))
    );
    assert_eq!(
        store
            .get(
                "workflows/pay@1",
                "charge",
                "runtime.wasi",
                "idem_42",
                10_500
            )
            .await
            .unwrap(),
        Some(json!({ "from": "wasi" }))
    );

    // At t=11_000 native entry expired, wasi entry (no TTL) persists
    assert_eq!(
        store
            .get("workflows/pay@1", "charge", "native", "idem_42", 11_000)
            .await
            .unwrap(),
        None
    );
    assert_eq!(store.purge_expired(11_000).await.unwrap(), 1);
    assert_eq!(
        store
            .get(
                "workflows/pay@1",
                "charge",
                "runtime.wasi",
                "idem_42",
                99_999
            )
            .await
            .unwrap(),
        Some(json!({ "from": "wasi" }))
    );
}

/// Port 3/6: `ConcurrencyLeaseStore` enforces limits, owner renewal, release, and TTL expiry.
pub async fn assert_lease_conformance<S: ConcurrencyLeaseStore>(store: &S) {
    assert!(
        store
            .acquire("cron", "nightly", 2, "node-a", 1_000, 1_000)
            .await
            .unwrap()
    );
    assert!(
        store
            .acquire("cron", "nightly", 2, "node-b", 1_000, 1_000)
            .await
            .unwrap()
    );
    // At limit=2 -> third distinct owner rejected
    assert!(
        !store
            .acquire("cron", "nightly", 2, "node-c", 1_000, 1_100)
            .await
            .unwrap()
    );
    // Existing owner renewal succeeds and extends lease
    assert!(
        store
            .acquire("cron", "nightly", 2, "node-a", 5_000, 1_200)
            .await
            .unwrap()
    );
    assert_eq!(
        store.active_count("cron", "nightly", 1_200).await.unwrap(),
        2
    );

    // Release node-b frees one slot
    store.release("cron", "nightly", "node-b").await.unwrap();
    assert_eq!(
        store.active_count("cron", "nightly", 1_200).await.unwrap(),
        1
    );
    assert!(
        store
            .acquire("cron", "nightly", 2, "node-c", 500, 1_200)
            .await
            .unwrap()
    );

    // At t=1_700 node-c expired (1_200 + 500), node-a still valid until 6_200
    assert_eq!(store.purge_expired(1_700).await.unwrap(), 1);
    assert_eq!(
        store.active_count("cron", "nightly", 1_700).await.unwrap(),
        1
    );
}

/// Port 4/6: `DispatchStore` enforces FIFO claims, heartbeats, expired lease re-claims, and completion.
pub async fn assert_dispatch_conformance<S: DispatchStore>(store: &S) {
    let item1 = DispatchItem {
        id: "job_1".to_owned(),
        queue: "emails".to_owned(),
        payload: json!({ "to": "a@example.com" }),
        status: DispatchStatus::Pending,
        claimed_by: None,
        lease_until_ms: None,
        attempts: 0,
        created_at_ms: 100,
        ..DispatchItem::default()
    };
    let item2 = DispatchItem {
        id: "job_2".to_owned(),
        queue: "emails".to_owned(),
        payload: json!({ "to": "b@example.com" }),
        status: DispatchStatus::Pending,
        claimed_by: None,
        lease_until_ms: None,
        attempts: 0,
        created_at_ms: 200,
        ..DispatchItem::default()
    };
    store.enqueue(&item1).await.unwrap();
    store.enqueue(&item2).await.unwrap();

    let claimed1 = store
        .claim_next("emails", "w1", 500, 1_000)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed1.id, "job_1");
    assert_eq!(claimed1.attempts, 1);

    // Wrong worker cannot heartbeat or complete
    assert!(!store.heartbeat("job_1", "w2", 500, 1_200).await.unwrap());
    assert!(!store.complete("job_1", "w2").await.unwrap());

    // Heartbeat extends job_1 lease to 2_000
    assert!(store.heartbeat("job_1", "w1", 800, 1_200).await.unwrap());

    // w2 claims job_2
    let claimed2 = store
        .claim_next("emails", "w2", 500, 1_200)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(claimed2.id, "job_2");

    // Release job_2 back to pending
    assert!(store.release_claim("job_2", "w2").await.unwrap());

    // At t=2_100 job_1 lease expired (2_000), so w3 can reclaim job_1 (oldest created_at_ms)
    let reclaimed = store
        .claim_next("emails", "w3", 500, 2_100)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reclaimed.id, "job_1");
    assert_eq!(reclaimed.attempts, 2);
    assert!(store.complete("job_1", "w3").await.unwrap());

    let final_job = store
        .claim_next("emails", "w3", 500, 2_200)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(final_job.id, "job_2");
    assert!(store.complete("job_2", "w3").await.unwrap());
    assert_eq!(
        store.claim_next("emails", "w3", 500, 2_300).await.unwrap(),
        None
    );
}

/// Queue model 2 (ADR 0051): a ranked claim takes the highest priority first and skips expired
/// and delayed messages, `retry_later` holds a message until its backoff, dead letters keep the
/// error and leave the live table, `expire` moves what timed out, and `redrive` puts one back.
pub async fn assert_queue_model_2_conformance<S: DispatchStore>(store: &S) {
    // Unique names: a Postgres database keeps the rows of earlier runs.
    let tag = format!(
        "{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let queue = format!("q2-{tag}");
    let msg = |id: &str, priority: i16, created: u64| DispatchItem {
        id: format!("{id}-{tag}"),
        queue: queue.clone(),
        payload: json!({ "n": id }),
        priority,
        created_at_ms: created,
        ..DispatchItem::default()
    };
    let id = |name: &str| format!("{name}-{tag}");
    store.enqueue(&msg("low", 0, 100)).await.unwrap();
    store.enqueue(&msg("high", 9, 300)).await.unwrap();
    store
        .enqueue(&DispatchItem {
            expires_at_ms: Some(500),
            ..msg("stale", 9, 50)
        })
        .await
        .unwrap();
    store
        .enqueue(&DispatchItem {
            run_after_ms: Some(5_000),
            ..msg("later", 9, 10)
        })
        .await
        .unwrap();

    let first = store
        .claim_ranked(&queue, "w1", 1_000, 1_000)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        first.id,
        id("high"),
        "highest priority first; expired and delayed skipped"
    );
    assert_eq!(first.attempts, 1);
    let second = store
        .claim_ranked(&queue, "w2", 10_000, 1_000)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(second.id, id("low"));
    assert_eq!(
        store
            .claim_ranked(&queue, "w3", 1_000, 1_000)
            .await
            .unwrap(),
        None
    );

    // A retry waits for its backoff, then comes back with its attempts counted.
    let error = json!({ "code": "psp_timeout", "message": "no answer" });
    assert!(
        !store
            .retry_later(&id("high"), "w2", 3_000, &error)
            .await
            .unwrap(),
        "only its holder"
    );
    assert!(
        store
            .retry_later(&id("high"), "w1", 3_000, &error)
            .await
            .unwrap()
    );
    assert_eq!(
        store
            .claim_ranked(&queue, "w3", 1_000, 2_000)
            .await
            .unwrap(),
        None
    );
    let again = store
        .claim_ranked(&queue, "w3", 10_000, 3_000)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (again.id.as_str(), again.attempts),
        (id("high").as_str(), 2)
    );

    // A dead letter leaves the live table with its error and reason.
    let failed = json!({ "code": "card_declined", "message": "declined" });
    assert!(
        store
            .dead_letter(&id("low"), "w2", DeadReason::Failed, &failed, 3_100)
            .await
            .unwrap()
    );
    assert!(
        !store
            .dead_letter(&id("low"), "w2", DeadReason::Failed, &failed, 3_100)
            .await
            .unwrap()
    );
    assert_eq!(
        store.expire(&queue, 3_200).await.unwrap(),
        1,
        "the stale message expired"
    );
    let dead = store.dead_letters(Some(&queue), 10).await.unwrap();
    let reasons: Vec<(String, DeadReason)> =
        dead.iter().map(|d| (d.item.id.clone(), d.reason)).collect();
    assert_eq!(
        reasons,
        vec![
            (id("stale"), DeadReason::Expired),
            (id("low"), DeadReason::Failed)
        ]
    );
    assert_eq!(dead[1].error.as_ref().unwrap()["code"], "card_declined");
    assert_eq!(dead[1].item.payload, json!({ "n": "low" }));

    let stats = store.queue_stats(3_300).await.unwrap();
    let mine = stats.iter().find(|q| q.queue == queue).unwrap();
    assert_eq!(
        (mine.ready, mine.delayed, mine.running, mine.dead),
        (0, 1, 1, 2)
    );

    // Redrive: back as a new message, due now, attempts 0; a second redrive finds nothing.
    assert!(store.redrive(&id("low"), 4_000).await.unwrap());
    assert!(!store.redrive(&id("low"), 4_000).await.unwrap());
    let back = store
        .claim_ranked(&queue, "w4", 1_000, 4_000)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((back.id.as_str(), back.attempts), (id("low").as_str(), 1));
    assert_eq!(store.dead_letters(Some(&queue), 10).await.unwrap().len(), 1);
}

/// CLOUD-221: a claim of several messages hands them out in the order single claims would, never
/// more than asked nor one that another worker holds, each claimed for its worker.
pub async fn assert_claim_many_conformance<S: DispatchStore>(store: &S) {
    let tag = format!(
        "{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let queue = format!("many-{tag}");
    for (name, priority, created) in [
        ("c", 0, 300),
        ("a", 0, 100),
        ("top", 5, 400),
        ("b", 0, 200),
        ("e", 0, 500),
        // Same moment as "e": the id decides.
        ("d", 0, 500),
    ] {
        store
            .enqueue(&DispatchItem {
                id: format!("{name}-{tag}"),
                queue: queue.clone(),
                payload: json!({}),
                priority,
                created_at_ms: created,
                ..DispatchItem::default()
            })
            .await
            .unwrap();
    }
    let mut got = Vec::new();
    for (worker, max, count) in [("w1", 4, 4), ("w2", 4, 2), ("w3", 4, 0)] {
        let jobs = store
            .claim_ranked_many(&queue, worker, 10_000, 1_000, max)
            .await
            .unwrap();
        assert_eq!(jobs.len(), count, "{worker}: {jobs:?}");
        for job in &jobs {
            assert_eq!(
                (job.claimed_by.as_deref(), job.attempts, job.lease_until_ms),
                (Some(worker), 1, Some(11_000))
            );
        }
        got.extend(jobs.into_iter().map(|job| job.id));
    }
    let order = ["top", "a", "b", "c", "d", "e"].map(|name| format!("{name}-{tag}"));
    assert_eq!(got, order);
}

/// BLOK-382: a message put aside while its run waits is not handed out, does not expire, counts as
/// running, and ends with its run: done when it completed or is gone, else a dead letter with the
/// run's error.
pub async fn assert_waiting_jobs_conformance<S: DispatchStore + RunJournal>(store: &S) {
    let tag = format!(
        "{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos())
    );
    let queue = format!("waits-{tag}");
    let id = |name: &str| format!("{name}-{tag}");
    let mut fences = Vec::new();
    for name in ["fine", "broken", "gone"] {
        let item = DispatchItem {
            id: id(name),
            queue: queue.clone(),
            payload: json!({ "n": name }),
            created_at_ms: 100,
            expires_at_ms: Some(2_000),
            ..DispatchItem::default()
        };
        store.enqueue(&item).await.unwrap();
        let run_id = format!("job:{}", id(name));
        if name != "gone" {
            let run = RunRecord {
                run_id: run_id.clone(),
                workflow_id: "workflows/slow@1".to_owned(),
                plan_hash: None,
                status: RunStatus::Running,
                input: json!({}),
                auth: None,
                output: None,
                error: None,
                wakeup_step_key: None,
                wakeup_at_ms: None,
                run_key: None,
                parent_run_id: None,
                abandoned: None,
                retry_of: None,
                cancel: None,
                waited_ms: 0,
                created_at_ms: 1_000,
                updated_at_ms: 1_000,
                lease: RunLease {
                    owner: Some("w1".to_owned()),
                    generation: 1,
                    attempt: 1,
                    lease_until_ms: Some(60_000),
                    next_at_ms: None,
                },
                facts: blok_engine::RunFacts::default(),
            };
            store.start_run(&run).await.unwrap();
        }
        fences.push(Fence {
            run_id,
            generation: 1,
        });
    }
    for job in store
        .claim_ranked_many(&queue, "w1", 1_000, 1_000, 4)
        .await
        .unwrap()
    {
        assert!(!store.wait_for_run(&job.id, "w2").await.unwrap());
        assert!(store.wait_for_run(&job.id, "w1").await.unwrap());
    }
    let later = store.claim_ranked(&queue, "w2", 1_000, 1_500).await;
    assert_eq!(later.unwrap(), None, "a waiting job was handed out");
    assert_eq!(store.expire(&queue, 5_000).await.unwrap(), 0);
    let stats = store.queue_stats(5_000).await.unwrap();
    let mine = stats.iter().find(|q| q.queue == queue).unwrap();
    assert_eq!((mine.ready, mine.delayed, mine.running), (0, 0, 3));

    assert_eq!(store.settle_waiting(&queue, 5_000).await.unwrap(), 2);
    assert_eq!(store.dead_letters(Some(&queue), 9).await.unwrap(), vec![]);
    let error = "[card_declined] (pay/charge@1): declined";
    let (done, failed) = (RunStatus::Completed, RunStatus::Failed);
    let end = store.complete_run(&fences[0], done, None, None, 6_000);
    end.await.unwrap();
    let end = store.complete_run(&fences[1], failed, None, Some(error), 6_000);
    end.await.unwrap();
    assert_eq!(store.settle_waiting(&queue, 7_000).await.unwrap(), 0);
    let dead = store.dead_letters(Some(&queue), 9).await.unwrap();
    assert_eq!(dead.len(), 1);
    assert_eq!(
        (&dead[0].item.id, dead[0].reason),
        (&id("broken"), DeadReason::Failed)
    );
    let why = json!({ "code": "card_declined", "message": "declined" });
    assert_eq!(dead[0].error, Some(why));
    let again = store.claim_ranked(&queue, "w2", 1_000, 8_000).await;
    assert_eq!(again.unwrap(), None, "an ended job came back");
}

/// Port 5/6: `TraceStore` records runs + spans and supports filtered queries.
pub async fn assert_trace_conformance<S: TraceStore>(store: &S) {
    store
        .save_run(&TraceRun {
            run_id: "tr_1".to_owned(),
            workflow_id: "workflows/checkout@1".to_owned(),
            ok: true,
            error_code: None,
            duration_ms: 12.5,
            started_at_ms: 1_000,
            trace_id: None,
            parent_span_id: None,
            facts: blok_engine::RunFacts::default(),
        })
        .await
        .unwrap();
    store
        .save_run(&TraceRun {
            run_id: "tr_2".to_owned(),
            workflow_id: "workflows/checkout@1".to_owned(),
            ok: false,
            error_code: Some("card_declined".to_owned()),
            duration_ms: 4.2,
            started_at_ms: 2_000,
            trace_id: None,
            parent_span_id: None,
            facts: blok_engine::RunFacts::default(),
        })
        .await
        .unwrap();
    store
        .save_span(&TraceSpan {
            values: Some(Box::new(kept_values())),
            run_id: "tr_1".to_owned(),
            span: Span {
                id: "billing/charge@1".to_owned(),
                kind: UnitKind::Node,
                parent: Some("workflows/checkout@1".to_owned()),
                key: Some("charge".to_owned()),
                ms: 8.0,
                attempts: 1,
                ok: true,
                error: None,
                path: Some("charge".to_owned()),
                within: None,
                branch: None,
            },
            recorded_at_ms: 1_008,
        })
        .await
        .unwrap();

    let failed = store
        .query_runs(&TraceQuery {
            workflow_id: Some("workflows/checkout@1".to_owned()),
            ok: Some(false),
            run_id: None,
            limit: 10,
            trace_id: None,
        })
        .await
        .unwrap();
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].run_id, "tr_2");

    let spans = store.get_spans("tr_1").await.unwrap();
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].span.id, "billing/charge@1");
    assert_eq!(spans[0].span.path.as_deref(), Some("charge"));
    assert_eq!(spans[0].values, Some(Box::new(kept_values())));
    assert_spans_keep_their_order_across_runs(store).await;
    assert_a_burst_of_traces_is_kept(store).await;
    assert_whole_runs_come_back_as_saved(store).await;
    assert_runs_and_outside_spans_are_found_by_trace(store).await;
}

/// CLOUD-15: runs are found by their W3C trace, a resumed run keeps its first execution's trace,
/// and outside spans are kept once per span id and listed oldest first.
async fn assert_runs_and_outside_spans_are_found_by_trace<S: TraceStore>(store: &S) {
    let trace = "4bf92f3577b34da6a3ce929d0e0e4736";
    let run = |run_id: &str, trace_id: &str, parent: Option<&str>| TraceRun {
        run_id: run_id.to_owned(),
        workflow_id: "workflows/hop@1".to_owned(),
        ok: true,
        error_code: None,
        duration_ms: 1.0,
        started_at_ms: 50,
        trace_id: Some(trace_id.to_owned()),
        parent_span_id: parent.map(str::to_owned),
        facts: blok_engine::RunFacts::default(),
    };
    store.save_run(&run("hop_a", trace, None)).await.unwrap();
    store
        .save_run(&run("hop_b", trace, Some("00f067aa0ba902b7")))
        .await
        .unwrap();
    store
        .save_run(&run("hop_c", "0af7651916cd43dd8448eb211c80319c", None))
        .await
        .unwrap();
    // A resume of `hop_b` came with no `traceparent`: its first execution's trace stays.
    store
        .save_run(&run("hop_b", "11111111111111111111111111111111", None))
        .await
        .unwrap();
    let query = TraceQuery {
        trace_id: Some(trace.to_owned()),
        limit: 10,
        ..TraceQuery::default()
    };
    let mut found = store.query_runs(&query).await.unwrap();
    found.sort_by(|a, b| a.run_id.cmp(&b.run_id));
    let ids: Vec<&str> = found.iter().map(|r| r.run_id.as_str()).collect();
    assert_eq!(ids, ["hop_a", "hop_b"]);
    assert_eq!(found[1].parent_span_id.as_deref(), Some("00f067aa0ba902b7"));

    let span = |id: &str, start: u64, name: &str| blok_engine::ExternalSpan {
        trace_id: trace.to_owned(),
        span_id: id.to_owned(),
        parent_span_id: Some("00f067aa0ba902b7".to_owned()),
        service: "inventory".to_owned(),
        name: name.to_owned(),
        kind: 2,
        start_unix_nano: start,
        end_unix_nano: start + 1_000,
        status_code: 1,
        status_message: None,
        attributes: serde_json::Map::from_iter([("http.route".to_owned(), json!("/hop"))]),
        received_at_ms: 60,
    };
    let first = [
        span("bbbbbbbbbbbbbbbb", 2_000, "late"),
        span("aaaaaaaaaaaaaaaa", 1_000, "early"),
    ];
    store.save_external_spans(&first).await.unwrap();
    // The exporter sent the batch again: kept once, first copy wins.
    store
        .save_external_spans(&[span("aaaaaaaaaaaaaaaa", 1_000, "again")])
        .await
        .unwrap();
    let kept = store.external_spans(trace, 10).await.unwrap();
    let names: Vec<&str> = kept.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["early", "late"]);
    assert_eq!(kept[0], first[1]);
    assert_eq!(store.external_spans(trace, 1).await.unwrap().len(), 1);
    assert_eq!(
        store
            .external_spans("0af7651916cd43dd8448eb211c80319c", 10)
            .await
            .unwrap()
            .len(),
        0
    );
}

/// Spans of several runs saved together keep each run's order, after the spans the run already had;
/// a run saved twice keeps its last save.
async fn assert_spans_keep_their_order_across_runs<S: TraceStore>(store: &S) {
    let span = |run_id: &str, id: &str| TraceSpan {
        values: None,
        run_id: run_id.to_owned(),
        span: Span {
            id: id.to_owned(),
            kind: UnitKind::Node,
            parent: None,
            key: None,
            ms: 1.0,
            attempts: 1,
            ok: true,
            error: None,
            path: None,
            within: None,
            branch: None,
        },
        recorded_at_ms: 1,
    };
    let run = |ok: bool| TraceRun {
        run_id: "order_1".to_owned(),
        workflow_id: "workflows/order@1".to_owned(),
        ok,
        error_code: None,
        duration_ms: 1.0,
        started_at_ms: 1,
        trace_id: None,
        parent_span_id: None,
        facts: blok_engine::RunFacts::default(),
    };
    store.save_span(&span("order_1", "a")).await.unwrap();
    store.flush().await.unwrap();
    for (run_id, id) in [
        ("order_2", "x"),
        ("order_1", "b"),
        ("order_2", "y"),
        ("order_1", "c"),
    ] {
        store.save_span(&span(run_id, id)).await.unwrap();
    }
    store.save_run(&run(false)).await.unwrap();
    store.save_run(&run(true)).await.unwrap();
    for (run_id, want) in [
        ("order_1", vec!["a", "b", "c"]),
        ("order_2", vec!["x", "y"]),
    ] {
        let spans = store.get_spans(run_id).await.unwrap();
        let ids: Vec<&str> = spans.iter().map(|s| s.span.id.as_str()).collect();
        assert_eq!(ids, want, "spans of {run_id}");
    }
    let one = TraceQuery {
        run_id: Some("order_1".to_owned()),
        limit: 10,
        ..TraceQuery::default()
    };
    let found = store.query_runs(&one).await.unwrap();
    assert_eq!(found.len(), 1);
    assert!(found[0].ok, "the run's last save wins");
}

/// A run saved with its spans at once (`save_whole_run`) reads back equal, in batches larger than a
/// statement, whatever its text holds; the one with a NUL is what Postgres `json` cannot read.
async fn assert_whole_runs_come_back_as_saved<S: TraceStore>(store: &S) {
    const RUNS: u64 = 1_200;
    let texts = [
        "plain",
        "quote \" and \\",
        "não é ASCII",
        "nul \0 inside",
        "line\nbreak",
    ];
    let saved = |n: u64| {
        let run_id = format!("whole_{n:04}");
        let text = texts[usize::try_from(n).unwrap() % texts.len()];
        let run = TraceRun {
            run_id: run_id.clone(),
            workflow_id: "workflows/whole@1".to_owned(),
            ok: n.is_multiple_of(2),
            error_code: (n % 2 == 1).then(|| "no_\"stock\"".to_owned()),
            duration_ms: 0.125,
            started_at_ms: RUNS - n,
            trace_id: Some(format!("{n:032x}")),
            parent_span_id: n.is_multiple_of(3).then(|| format!("{n:016x}")),
            facts: blok_engine::RunFacts::default(),
        };
        let span = |id: &str, at: u64| TraceSpan {
            values: (id == "second").then(|| Box::new(kept_values())),
            run_id: run_id.clone(),
            span: Span {
                id: id.to_owned(),
                kind: UnitKind::Node,
                parent: None,
                key: Some(text.to_owned()),
                ms: 0.5,
                attempts: 1,
                ok: true,
                error: None,
                path: Some(id.to_owned()),
                within: None,
                branch: None,
            },
            recorded_at_ms: at,
        };
        (run, vec![span("first", 9), span("second", 8)])
    };
    for n in 0..RUNS {
        let (run, spans) = saved(n);
        store.save_whole_run(run, spans).await.unwrap();
    }
    let query = TraceQuery {
        workflow_id: Some("workflows/whole@1".to_owned()),
        limit: 2_000,
        ..TraceQuery::default()
    };
    let want: Vec<TraceRun> = (0..RUNS).map(|n| saved(n).0).collect();
    assert_eq!(store.query_runs(&query).await.unwrap(), want);
    for n in 0..10 {
        let (run, spans) = saved(n);
        assert_eq!(store.get_spans(&run.run_id).await.unwrap(), spans);
    }
}

/// What `keepValues` keeps of a step, with a NUL, which a Postgres `json` value cannot hold.
fn kept_values() -> StepValues {
    StepValues {
        input: Some(json!({ "cents": 990, "note": "a \"b\" \u{0}" })),
        output: None,
        message: Some("No stock.".to_owned()),
        too_large: true,
        given: None,
        not_stored: None,
    }
}

/// More runs at once than Postgres has locks for (64 per connection, shared): all are kept, and
/// one is found by id.
async fn assert_a_burst_of_traces_is_kept<S: TraceStore>(store: &S) {
    const RUNS: u64 = 20_000;
    for n in 0..RUNS {
        let run_id = format!("burst_{n}");
        let run = TraceRun {
            run_id: run_id.clone(),
            workflow_id: "workflows/burst@1".to_owned(),
            ok: true,
            error_code: None,
            duration_ms: 1.0,
            started_at_ms: n,
            trace_id: None,
            parent_span_id: None,
            facts: blok_engine::RunFacts::default(),
        };
        store.save_run(&run).await.unwrap();
        let span = Span {
            id: "n/a@1".to_owned(),
            kind: UnitKind::Node,
            parent: Some("workflows/burst@1".to_owned()),
            key: Some("a".to_owned()),
            ms: 1.0,
            attempts: 1,
            ok: true,
            error: None,
            path: None,
            within: None,
            branch: None,
        };
        let span = TraceSpan {
            values: None,
            run_id,
            span,
            recorded_at_ms: n,
        };
        store.save_span(&span).await.unwrap();
    }
    let burst = TraceQuery {
        workflow_id: Some("workflows/burst@1".to_owned()),
        limit: 30_000,
        ..TraceQuery::default()
    };
    assert_eq!(store.query_runs(&burst).await.unwrap().len(), 20_000);
    let one = TraceQuery {
        run_id: Some("burst_7".to_owned()),
        limit: 10,
        ..TraceQuery::default()
    };
    let found = store.query_runs(&one).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].started_at_ms, 7);
    assert_eq!(store.get_spans("burst_7").await.unwrap().len(), 1);
}

/// Port 6/6: `StudioMetadataStore` namespace isolation, upsert, list, and delete.
pub async fn assert_metadata_conformance<S: StudioMetadataStore>(store: &S) {
    store
        .put(&MetadataRecord {
            namespace: "dashboards".to_owned(),
            key: "ops".to_owned(),
            value: json!({ "title": "Ops v1" }),
            updated_at_ms: 100,
        })
        .await
        .unwrap();
    store
        .put(&MetadataRecord {
            namespace: "dashboards".to_owned(),
            key: "ops".to_owned(),
            value: json!({ "title": "Ops v2" }),
            updated_at_ms: 200,
        })
        .await
        .unwrap();
    store
        .put(&MetadataRecord {
            namespace: "webhooks".to_owned(),
            key: "ops".to_owned(),
            value: json!({ "url": "https://example.com" }),
            updated_at_ms: 200,
        })
        .await
        .unwrap();

    let late = MetadataRecord {
        namespace: "dashboards".to_owned(),
        key: "ops".to_owned(),
        value: json!({ "title": "late" }),
        updated_at_ms: 300,
    };
    assert!(!store.put_new(&late).await.unwrap(), "there is one");
    let rec = store.get("dashboards", "ops").await.unwrap().unwrap();
    assert_eq!(rec.value, json!({ "title": "Ops v2" }));
    let first = MetadataRecord {
        namespace: "first".to_owned(),
        ..late
    };
    assert!(store.put_new(&first).await.unwrap());
    assert!(store.get("first", "ops").await.unwrap().is_some());
    assert_eq!(store.list("dashboards").await.unwrap().len(), 1);
    assert!(store.delete("dashboards", "ops").await.unwrap());
    assert!(!store.delete("dashboards", "ops").await.unwrap());
    assert!(store.get("webhooks", "ops").await.unwrap().is_some());
}

struct CountingNode {
    contract: NodeContract,
    calls: Arc<AtomicU32>,
    fail_once: Option<Arc<AtomicBool>>,
    always_business_err: Option<&'static str>,
    log_tag: Option<(String, Arc<Mutex<Vec<String>>>)>,
}

#[async_trait]
impl NodeHandler for CountingNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let count = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some((tag, log)) = &self.log_tag {
            log.lock().unwrap().push(tag.clone());
        }
        if let Some(flag) = &self.fail_once
            && flag.swap(false, Ordering::SeqCst)
        {
            return Err(BlokError::unexpected(
                "simulated SIGKILL crash",
                &self.contract.id,
            ));
        }
        if let Some(code) = self.always_business_err {
            return Err(ctx.fail(code, "permanent decline"));
        }
        Ok(json!({ "ok": true, "call": count }))
    }
}

/// A node with an effect: a run that calls it is durable, so these cases exercise the journal.
fn effect_contract(id: &str, errors: Vec<&str>) -> NodeContract {
    let mut contract = simple_contract(id, errors);
    contract.effects = vec!["test".to_owned()];
    contract
}

fn simple_contract(id: &str, errors: Vec<&str>) -> NodeContract {
    let mut out = BTreeMap::new();
    out.insert("ok".to_owned(), JsonSchema::kind("boolean"));
    out.insert("call".to_owned(), JsonSchema::kind("integer"));
    let mut c = NodeContract::new(
        id,
        JsonSchema::object(BTreeMap::new(), vec![]),
        JsonSchema::object(out, vec!["ok".to_owned(), "call".to_owned()]).closed(),
    );
    c.errors = errors.into_iter().map(ToOwned::to_owned).collect();
    c
}

/// Runs each scenario in turn, bounded by [`within`].
macro_rules! scenarios {
    ($open:expr; $($scenario:ident),* $(,)?) => {
        $( within(stringify!($scenario), $scenario($open)).await; )*
    };
}

/// Chaos suite proving DBOS-style crash-replay memoization, durable `wait`, and post-restart LIFO `undo`.
///
/// `open_store` is invoked fresh after every simulated crash so file-backed SQL stores prove real
/// durability across completely dropped connection pools and freshly constructed `Engine` instances!
pub async fn assert_durable_crash_replay_wait_and_undo<F, Fut, S>(open_store: F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    scenarios!(
        &open_store;
        assert_crash_replay_skips_completed_steps,
        assert_durable_wait_and_wakeup,
        assert_post_crash_lifo_undo_compensation,
        assert_effect_free_steps_ride_the_next_durable_write,
        assert_a_read_only_run_skips_the_journal,
        assert_resume_replays_the_stored_plan,
        assert_orphaned_run_is_claimed_after_its_lease,
        assert_a_job_delivered_again_runs_its_next_attempt,
        assert_a_job_delivered_again_under_its_own_lease_waits,
        assert_a_live_run_keeps_its_lease,
        assert_two_engines_never_claim_the_same_run,
        assert_claimed_runs_execute_concurrently,
        assert_retryable_errors_retry_with_backoff,
        assert_retries_zero_never_retries,
        assert_a_refused_start_is_not_a_start,
        assert_a_start_the_host_refused_is_not_a_start,
        assert_a_refused_request_is_sent_again,
        assert_waits_resume_at_their_own_time,
        assert_signals_reach_waiting_runs,
        assert_a_suspension_sees_a_signal_that_came_first,
        assert_a_sub_workflow_step_resumes_and_undoes_with_its_run,
        assert_child_runs_fan_out_and_survive_a_crash,
        assert_child_runs_queue_on_a_busy_key,
        assert_a_late_step_alerts_once_and_resolves,
        assert_a_crash_mid_unwind_resumes_the_undos,
        assert_a_failed_undo_leaves_the_run_stuck_until_abandoned,
        assert_an_ended_run_forgets_what_it_answered,
        assert_a_resumed_run_forgets_what_came_before,
        assert_a_child_keeps_its_output_for_its_parent,
        assert_a_keyed_run_keeps_its_answer,
        assert_a_failed_run_forgets_unless_it_is_started_again,
    );
}

/// A scenario that never ends fails by name (BLOK-255) instead of holding the suite for hours.
async fn within(scenario: &str, run: impl Future<Output = ()>) {
    let ended = tokio::time::timeout(Duration::from_mins(2), run).await;
    assert!(ended.is_ok(), "{scenario} did not end in 2 minutes");
}

async fn assert_crash_replay_skips_completed_steps<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let step1_calls = Arc::new(AtomicU32::new(0));
    let step2_calls = Arc::new(AtomicU32::new(0));
    let step3_calls = Arc::new(AtomicU32::new(0));
    let crash_flag = Arc::new(AtomicBool::new(true));

    let wf = Workflow {
        input: None,
        schema: None,
        name: "CrashReplay".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: None,
        steps: vec![
            Entry::Step(Step {
                name: "s1".to_owned(),
                node: "chaos/s1@1".to_owned(),
                inputs: OrderedInputs::new(),
                connect: BTreeMap::new(),
                sealed: BTreeMap::new(),
                stream: None,
                condition: None,
                each: None,
                concurrency: None,
                until: None,
                retries: None,
                deadline: None,
                off: false,
                never_store: false,
                on_error: None,
                catch: None,
                undo: None,
                output: None,
            }),
            Entry::Step(Step {
                name: "s2".to_owned(),
                node: "chaos/s2@1".to_owned(),
                inputs: OrderedInputs::new(),
                connect: BTreeMap::new(),
                sealed: BTreeMap::new(),
                stream: None,
                condition: None,
                each: None,
                concurrency: None,
                until: None,
                retries: None,
                deadline: None,
                off: false,
                never_store: false,
                on_error: None,
                catch: None,
                undo: None,
                output: None,
            }),
            Entry::Step(Step {
                name: "s3".to_owned(),
                node: "chaos/s3@1".to_owned(),
                inputs: OrderedInputs::new(),
                connect: BTreeMap::new(),
                sealed: BTreeMap::new(),
                stream: None,
                condition: None,
                each: None,
                concurrency: None,
                until: None,
                retries: None,
                deadline: None,
                off: false,
                never_store: false,
                on_error: None,
                catch: None,
                undo: None,
                output: None,
            }),
        ],
        result: Some(json!({ "s1": "${s1.call}", "s2": "${s2.call}", "s3": "${s3.call}" })),
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    };

    // Process 1: runs s1, s2, then crashes on s3 -> drop Engine AND Store!
    {
        let store = Arc::new(open_store().await);
        let (engine, _) = EngineBuilder::new()
            .node(Arc::new(CountingNode {
                contract: effect_contract("chaos/s1@1", vec![]),
                calls: Arc::clone(&step1_calls),
                fail_once: None,
                always_business_err: None,
                log_tag: None,
            }))
            .node(Arc::new(CountingNode {
                contract: effect_contract("chaos/s2@1", vec![]),
                calls: Arc::clone(&step2_calls),
                fail_once: None,
                always_business_err: None,
                log_tag: None,
            }))
            .node(Arc::new(CountingNode {
                contract: effect_contract("chaos/s3@1", vec![]),
                calls: Arc::clone(&step3_calls),
                fail_once: Some(Arc::clone(&crash_flag)),
                always_business_err: None,
                log_tag: None,
            }))
            .workflow("workflows/crash-replay@1", wf.clone())
            .journal(store)
            .build()
            .unwrap();

        let err = engine
            .call_with_options(
                "workflows/crash-replay@1",
                json!({}),
                CallOptions {
                    run_id: Some("run_crash_1".to_owned()),
                    ..CallOptions::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, "unexpected");
        assert_eq!(step1_calls.load(Ordering::SeqCst), 1);
        assert_eq!(step2_calls.load(Ordering::SeqCst), 1);
        assert_eq!(step3_calls.load(Ordering::SeqCst), 1);
    }

    // Process 2 (fresh restart from durable store): resumes `run_crash_1`
    {
        let store = Arc::new(open_store().await);
        let (engine, _) = EngineBuilder::new()
            .node(Arc::new(CountingNode {
                contract: effect_contract("chaos/s1@1", vec![]),
                calls: Arc::clone(&step1_calls),
                fail_once: None,
                always_business_err: None,
                log_tag: None,
            }))
            .node(Arc::new(CountingNode {
                contract: effect_contract("chaos/s2@1", vec![]),
                calls: Arc::clone(&step2_calls),
                fail_once: None,
                always_business_err: None,
                log_tag: None,
            }))
            .node(Arc::new(CountingNode {
                contract: effect_contract("chaos/s3@1", vec![]),
                calls: Arc::clone(&step3_calls),
                fail_once: Some(Arc::clone(&crash_flag)),
                always_business_err: None,
                log_tag: None,
            }))
            .workflow("workflows/crash-replay@1", wf)
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .build()
            .unwrap();

        let out = engine.resume_run("run_crash_1").await.unwrap();
        assert_eq!(out, json!({ "s1": 1, "s2": 1, "s3": 2 }));
        // s1 and s2 were NEVER re-executed!
        assert_eq!(step1_calls.load(Ordering::SeqCst), 1);
        assert_eq!(step2_calls.load(Ordering::SeqCst), 1);
        assert_eq!(step3_calls.load(Ordering::SeqCst), 2);
        assert_eq!(
            store.get_run("run_crash_1").await.unwrap().unwrap().status,
            RunStatus::Completed
        );
    }
}

async fn assert_durable_wait_and_wakeup<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let before_calls = Arc::new(AtomicU32::new(0));
    let after_calls = Arc::new(AtomicU32::new(0));
    let undo_calls = Arc::new(AtomicU32::new(0));
    let clock = Arc::new(FixedClock::new(100_000));

    let wf = Workflow {
        input: None,
        schema: None,
        name: "DurableWait".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: None,
        steps: vec![
            Entry::Step(Step {
                name: "before".to_owned(),
                node: "wait/before@1".to_owned(),
                inputs: OrderedInputs::new(),
                connect: BTreeMap::new(),
                sealed: BTreeMap::new(),
                stream: None,
                condition: None,
                each: None,
                concurrency: None,
                until: None,
                retries: None,
                deadline: None,
                off: false,
                never_store: false,
                on_error: None,
                catch: None,
                undo: Some(vec![Entry::Step(Step {
                    name: "undo_before".to_owned(),
                    node: "wait/undo@1".to_owned(),
                    inputs: OrderedInputs::new(),
                    connect: BTreeMap::new(),
                    sealed: BTreeMap::new(),
                    stream: None,
                    condition: None,
                    each: None,
                    concurrency: None,
                    until: None,
                    retries: None,
                    deadline: None,
                    off: false,
                    never_store: false,
                    on_error: None,
                    catch: None,
                    undo: None,
                    output: None,
                })]),
                output: None,
            }),
            Entry::Wait(WaitEntry {
                name: None,
                wait: WaitSpec {
                    duration: Some("30s".to_owned()),
                    until: None,
                    event: None,
                    timeout: None,
                    on_timeout: OnTimeout::Fail,
                },
            }),
            Entry::Step(Step {
                name: "after".to_owned(),
                node: "wait/after@1".to_owned(),
                inputs: OrderedInputs::new(),
                connect: BTreeMap::new(),
                sealed: BTreeMap::new(),
                stream: None,
                condition: None,
                each: None,
                concurrency: None,
                until: None,
                retries: None,
                deadline: None,
                off: false,
                never_store: false,
                on_error: None,
                catch: None,
                undo: None,
                output: None,
            }),
        ],
        result: Some(json!({ "before": "${before.call}", "after": "${after.call}" })),
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    };

    // Process 1: runs `before`, hits `wait: { for: "30s" }` -> suspends (202), NO undo executed!
    {
        let store = Arc::new(open_store().await);
        let (engine, _) = EngineBuilder::new()
            .node(Arc::new(CountingNode {
                contract: simple_contract("wait/before@1", vec![]),
                calls: Arc::clone(&before_calls),
                fail_once: None,
                always_business_err: None,
                log_tag: None,
            }))
            .node(Arc::new(CountingNode {
                contract: simple_contract("wait/after@1", vec![]),
                calls: Arc::clone(&after_calls),
                fail_once: None,
                always_business_err: None,
                log_tag: None,
            }))
            .node(Arc::new(CountingNode {
                contract: simple_contract("wait/undo@1", vec![]),
                calls: Arc::clone(&undo_calls),
                fail_once: None,
                always_business_err: None,
                log_tag: None,
            }))
            .workflow("workflows/durable-wait@1", wf.clone())
            .clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .journal(store)
            .build()
            .unwrap();

        let err = engine
            .call_with_options(
                "workflows/durable-wait@1",
                json!({}),
                CallOptions {
                    run_id: Some("run_wait_1".to_owned()),
                    ..CallOptions::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, CODE_WORKFLOW_SUSPENDED);
        assert_eq!(err.http_status, Some(202));
        assert_eq!(before_calls.load(Ordering::SeqCst), 1);
        assert_eq!(after_calls.load(Ordering::SeqCst), 0);
        assert_eq!(undo_calls.load(Ordering::SeqCst), 0);
    }

    // Process 2 (fresh restart): advance clock +29s (not due), then +2s (due!)
    {
        let store = Arc::new(open_store().await);
        let (engine, _) = EngineBuilder::new()
            .node(Arc::new(CountingNode {
                contract: simple_contract("wait/before@1", vec![]),
                calls: Arc::clone(&before_calls),
                fail_once: None,
                always_business_err: None,
                log_tag: None,
            }))
            .node(Arc::new(CountingNode {
                contract: simple_contract("wait/after@1", vec![]),
                calls: Arc::clone(&after_calls),
                fail_once: None,
                always_business_err: None,
                log_tag: None,
            }))
            .node(Arc::new(CountingNode {
                contract: simple_contract("wait/undo@1", vec![]),
                calls: Arc::clone(&undo_calls),
                fail_once: None,
                always_business_err: None,
                log_tag: None,
            }))
            .workflow("workflows/durable-wait@1", wf)
            .clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .build()
            .unwrap();

        clock.advance_ms(29_000);
        assert_eq!(engine.process_claimed(10).await.unwrap().len(), 0);

        clock.advance_ms(2_000);
        let resumed = engine.process_claimed(10).await.unwrap();
        assert_eq!(resumed.len(), 1);
        assert_eq!(resumed[0].0, "run_wait_1");
        assert_eq!(
            resumed[0].1.as_ref().unwrap(),
            &json!({ "before": 1, "after": 1 })
        );
        // `before` was memoized, `after` ran once, `undo` never ran!
        assert_eq!(before_calls.load(Ordering::SeqCst), 1);
        assert_eq!(after_calls.load(Ordering::SeqCst), 1);
        assert_eq!(undo_calls.load(Ordering::SeqCst), 0);
        assert_eq!(
            store.get_run("run_wait_1").await.unwrap().unwrap().status,
            RunStatus::Completed
        );
    }
}

async fn assert_post_crash_lifo_undo_compensation<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let s1_calls = Arc::new(AtomicU32::new(0));
    let s2_calls = Arc::new(AtomicU32::new(0));
    let undo_order = Arc::new(Mutex::new(Vec::<String>::new()));

    let wf = Workflow {
        input: None,
        schema: None,
        name: "PostCrashUndo".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: None,
        steps: vec![
            Entry::Step(Step {
                name: "reserve".to_owned(),
                node: "saga/reserve@1".to_owned(),
                inputs: OrderedInputs::new(),
                connect: BTreeMap::new(),
                sealed: BTreeMap::new(),
                stream: None,
                condition: None,
                each: None,
                concurrency: None,
                until: None,
                retries: None,
                deadline: None,
                off: false,
                never_store: false,
                on_error: None,
                catch: None,
                undo: Some(vec![Entry::Step(Step {
                    name: "release".to_owned(),
                    node: "saga/release@1".to_owned(),
                    inputs: OrderedInputs::new(),
                    connect: BTreeMap::new(),
                    sealed: BTreeMap::new(),
                    stream: None,
                    condition: None,
                    each: None,
                    concurrency: None,
                    until: None,
                    retries: None,
                    deadline: None,
                    off: false,
                    never_store: false,
                    on_error: None,
                    catch: None,
                    undo: None,
                    output: None,
                })]),
                output: None,
            }),
            Entry::Step(Step {
                name: "hold".to_owned(),
                node: "saga/hold@1".to_owned(),
                inputs: OrderedInputs::new(),
                connect: BTreeMap::new(),
                sealed: BTreeMap::new(),
                stream: None,
                condition: None,
                each: None,
                concurrency: None,
                until: None,
                retries: None,
                deadline: None,
                off: false,
                never_store: false,
                on_error: None,
                catch: None,
                undo: Some(vec![Entry::Step(Step {
                    name: "unhold".to_owned(),
                    node: "saga/unhold@1".to_owned(),
                    inputs: OrderedInputs::new(),
                    connect: BTreeMap::new(),
                    sealed: BTreeMap::new(),
                    stream: None,
                    condition: None,
                    each: None,
                    concurrency: None,
                    until: None,
                    retries: None,
                    deadline: None,
                    off: false,
                    never_store: false,
                    on_error: None,
                    catch: None,
                    undo: None,
                    output: None,
                })]),
                output: None,
            }),
            Entry::Wait(WaitEntry {
                name: None,
                // Due by the time process 2 resumes: a resume re-checks the wait (ADR 0022).
                wait: WaitSpec {
                    duration: Some("1ms".to_owned()),
                    until: None,
                    event: None,
                    timeout: None,
                    on_timeout: OnTimeout::Fail,
                },
            }),
            Entry::Step(Step {
                name: "capture".to_owned(),
                node: "saga/capture@1".to_owned(),
                inputs: OrderedInputs::new(),
                connect: BTreeMap::new(),
                sealed: BTreeMap::new(),
                stream: None,
                condition: None,
                each: None,
                concurrency: None,
                until: None,
                retries: None,
                deadline: None,
                off: false,
                never_store: false,
                on_error: None,
                catch: None,
                undo: None,
                output: None,
            }),
        ],
        result: None,
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    };

    // Process 1: reserve + hold commit to journal, then workflow suspends at `wait` -> process dies
    {
        let store = Arc::new(open_store().await);
        let (engine, _) = EngineBuilder::new()
            .node(Arc::new(CountingNode {
                contract: simple_contract("saga/reserve@1", vec![]),
                calls: Arc::clone(&s1_calls),
                fail_once: None,
                always_business_err: None,
                log_tag: None,
            }))
            .node(Arc::new(CountingNode {
                contract: simple_contract("saga/hold@1", vec![]),
                calls: Arc::clone(&s2_calls),
                fail_once: None,
                always_business_err: None,
                log_tag: None,
            }))
            .node(Arc::new(CountingNode {
                contract: simple_contract("saga/capture@1", vec!["payment_failed"]),
                calls: Arc::new(AtomicU32::new(0)),
                fail_once: None,
                always_business_err: Some("payment_failed"),
                log_tag: None,
            }))
            .node(Arc::new(CountingNode {
                contract: simple_contract("saga/release@1", vec![]),
                calls: Arc::new(AtomicU32::new(0)),
                fail_once: None,
                always_business_err: None,
                log_tag: Some(("release".to_owned(), Arc::clone(&undo_order))),
            }))
            .node(Arc::new(CountingNode {
                contract: simple_contract("saga/unhold@1", vec![]),
                calls: Arc::new(AtomicU32::new(0)),
                fail_once: None,
                always_business_err: None,
                log_tag: Some(("unhold".to_owned(), Arc::clone(&undo_order))),
            }))
            .workflow("workflows/saga@1", wf.clone())
            .journal(store)
            .build()
            .unwrap();

        let err = engine
            .call_with_options(
                "workflows/saga@1",
                json!({}),
                CallOptions {
                    run_id: Some("run_saga_1".to_owned()),
                    ..CallOptions::default()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(err.code, CODE_WORKFLOW_SUSPENDED);
        assert_eq!(s1_calls.load(Ordering::SeqCst), 1);
        assert_eq!(s2_calls.load(Ordering::SeqCst), 1);
    }

    // Process 2 (fresh restart): resumes run, `capture` fails -> MUST run `unhold` THEN `release`!
    {
        let store = Arc::new(open_store().await);
        let (engine, _) = EngineBuilder::new()
            .node(Arc::new(CountingNode {
                contract: simple_contract("saga/reserve@1", vec![]),
                calls: Arc::clone(&s1_calls),
                fail_once: None,
                always_business_err: None,
                log_tag: None,
            }))
            .node(Arc::new(CountingNode {
                contract: simple_contract("saga/hold@1", vec![]),
                calls: Arc::clone(&s2_calls),
                fail_once: None,
                always_business_err: None,
                log_tag: None,
            }))
            .node(Arc::new(CountingNode {
                contract: simple_contract("saga/capture@1", vec!["payment_failed"]),
                calls: Arc::new(AtomicU32::new(0)),
                fail_once: None,
                always_business_err: Some("payment_failed"),
                log_tag: None,
            }))
            .node(Arc::new(CountingNode {
                contract: simple_contract("saga/release@1", vec![]),
                calls: Arc::new(AtomicU32::new(0)),
                fail_once: None,
                always_business_err: None,
                log_tag: Some(("release".to_owned(), Arc::clone(&undo_order))),
            }))
            .node(Arc::new(CountingNode {
                contract: simple_contract("saga/unhold@1", vec![]),
                calls: Arc::new(AtomicU32::new(0)),
                fail_once: None,
                always_business_err: None,
                log_tag: Some(("unhold".to_owned(), Arc::clone(&undo_order))),
            }))
            .workflow("workflows/saga@1", wf)
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .build()
            .unwrap();

        // Past the 1 ms wait: a resume re-checks it instead of skipping it.
        tokio::time::sleep(Duration::from_millis(5)).await;
        let err = engine.resume_run("run_saga_1").await.unwrap_err();
        assert_eq!(err.code, "payment_failed");
        // Forward steps were NOT re-executed!
        assert_eq!(s1_calls.load(Ordering::SeqCst), 1);
        assert_eq!(s2_calls.load(Ordering::SeqCst), 1);
        // LIFO undo order: unhold (step 2) -> release (step 1)
        assert_eq!(
            *undo_order.lock().unwrap(),
            vec!["unhold".to_owned(), "release".to_owned()]
        );
        let run = store.get_run("run_saga_1").await.unwrap().unwrap();
        assert_eq!(run.status, RunStatus::Compensated);
        let recorded_undos = store.list_undos("run_saga_1").await.unwrap();
        assert_eq!(recorded_undos.len(), 2);
    }
}

/// Counts its calls; while `stall` is set, its first call never returns (the process dies there).
struct StallOnceNode {
    contract: NodeContract,
    calls: Arc<AtomicU32>,
    stall: Arc<AtomicBool>,
}

#[async_trait]
impl NodeHandler for StallOnceNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let count = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.stall.swap(false, Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        Ok(json!({ "ok": true, "call": count }))
    }
}

/// The `ctx.attempt` and `ctx.stepKey` of each call.
/// What each call saw: `(attempt, step key, step starts)`.
type Seen = Arc<Mutex<Vec<(u32, Option<String>, u32)>>>;

/// Keeps what each call sees; its first call never returns.
struct AttemptNode {
    contract: NodeContract,
    seen: Seen,
}

#[async_trait]
impl NodeHandler for AttemptNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let call = {
            let mut seen = self.seen.lock().unwrap();
            seen.push((ctx.attempt, ctx.step_key.clone(), ctx.step_starts));
            seen.len()
        };
        if call == 1 {
            std::future::pending::<()>().await;
        }
        Ok(json!({ "ok": true, "call": call }))
    }
}

fn plain_step(name: &str, node: &str) -> Entry {
    Entry::Step(Step {
        name: name.to_owned(),
        node: node.to_owned(),
        inputs: OrderedInputs::new(),
        connect: BTreeMap::new(),
        sealed: BTreeMap::new(),
        stream: None,
        condition: None,
        each: None,
        concurrency: None,
        until: None,
        retries: None,
        deadline: None,
        off: false,
        never_store: false,
        on_error: None,
        catch: None,
        undo: None,
        output: None,
    })
}

/// `p1` (no effects), `e1` (effect `http`), `p2` (no effects), then `last`, which stalls once.
fn deferred_engine<S: RunJournal + 'static>(
    store: Arc<S>,
    calls: &[Arc<AtomicU32>; 4],
    stall: &Arc<AtomicBool>,
) -> blok_engine::Engine {
    let mut effectful = simple_contract("chaos/e1@1", vec![]);
    effectful.effects = vec!["http".to_owned()];
    let counting = |contract, calls: &Arc<AtomicU32>| CountingNode {
        contract,
        calls: Arc::clone(calls),
        fail_once: None,
        always_business_err: None,
        log_tag: None,
    };
    let wf = Workflow {
        input: None,
        schema: None,
        name: "DeferredSteps".to_owned(),
        description: None,
        version: Some("1.0.0".to_owned()),
        trigger: None,
        steps: vec![
            plain_step("p1", "chaos/p1@1"),
            plain_step("e1", "chaos/e1@1"),
            plain_step("p2", "chaos/p2@1"),
            plain_step("last", "chaos/last@1"),
        ],
        result: Some(json!({
            "p1": "${p1.call}", "e1": "${e1.call}", "p2": "${p2.call}", "last": "${last.call}"
        })),
        response: None,
        tags: std::collections::BTreeMap::new(),
        timeout: None,
        never_store: false,
        continuous: false,
    };
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(counting(
            simple_contract("chaos/p1@1", vec![]),
            &calls[0],
        )))
        .node(Arc::new(counting(effectful, &calls[1])))
        .node(Arc::new(counting(
            simple_contract("chaos/p2@1", vec![]),
            &calls[2],
        )))
        .node(Arc::new(StallOnceNode {
            contract: simple_contract("chaos/last@1", vec![]),
            calls: Arc::clone(&calls[3]),
            stall: Arc::clone(stall),
        }))
        .workflow("workflows/deferred-steps@1", wf)
        .journal(store)
        // Long enough that a slow database (CI Postgres) answers every renewal well within it.
        .run_lease_ms(DEFERRED_LEASE_MS)
        .build()
        .unwrap();
    engine
}

const DEFERRED_LEASE_MS: u64 = 1_000;

/// Waits until `run_id`'s stored lease is past by the wall clock (the engine's default clock).
async fn wait_for_lease_to_lapse<S: RunJournal>(store: &S, run_id: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let record = store.get_run(run_id).await.unwrap().unwrap();
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis();
        match record.lease.lease_until_ms {
            Some(until) if u128::from(until) >= now_ms => {}
            _ => return,
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the lease of {run_id} never lapsed"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// Results of steps without effects wait for the run's next durable write: the one `e1` used is
/// committed with it, and the one after it dies with the process and runs again on replay.
async fn assert_effect_free_steps_ride_the_next_durable_write<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let calls: [Arc<AtomicU32>; 4] = Default::default();
    let stall = Arc::new(AtomicBool::new(true));

    // Process 1 dies inside `last`: no error, no run end, just gone.
    {
        let engine = deferred_engine(Arc::new(open_store().await), &calls, &stall);
        let options = CallOptions {
            run_id: Some("run_deferred_1".to_owned()),
            ..CallOptions::default()
        };
        let run = engine.call_with_options("workflows/deferred-steps@1", json!({}), options);
        // Once `last` was called, however slow the database: a death before it would leave the
        // stall for process 2, whose run would then never end (BLOK-255).
        tokio::select! {
            out = run => panic!("the stalled step should never return: {out:?}"),
            () = wait_until(|| calls[3].load(Ordering::SeqCst) == 1) => {}
        }
    }

    // The dead process held the run: it is resumed once that lease runs out, as the journal
    // records it, so a renewal still in flight when the process died is waited out too.
    let store = Arc::new(open_store().await);
    wait_for_lease_to_lapse(store.as_ref(), "run_deferred_1").await;
    let engine = deferred_engine(Arc::clone(&store), &calls, &stall);
    let out = engine.resume_run("run_deferred_1").await.unwrap();
    assert_eq!(out, json!({ "p1": 1, "e1": 1, "p2": 2, "last": 2 }));
    assert_eq!(
        store
            .get_run("run_deferred_1")
            .await
            .unwrap()
            .unwrap()
            .status,
        RunStatus::Completed
    );
}

fn counting(id: &str, calls: &Arc<AtomicU32>) -> Arc<CountingNode> {
    Arc::new(CountingNode {
        contract: effect_contract(id, vec![]),
        calls: Arc::clone(calls),
        fail_once: None,
        always_business_err: None,
        log_tag: None,
    })
}

/// A run whose nodes only read the database (`db.read`) leaves no journal; one that also writes
/// (`db`) is journaled.
async fn assert_a_read_only_run_skips_the_journal<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let calls = Arc::new(AtomicU32::new(0));
    let node = |id: &str, effect: &str| {
        let mut contract = simple_contract(id, vec![]);
        contract.effects = vec![effect.to_owned()];
        Arc::new(CountingNode {
            contract,
            calls: Arc::clone(&calls),
            fail_once: None,
            always_business_err: None,
            log_tag: None,
        })
    };
    let workflow = |steps: Value| serde_json::from_value(json!({ "name": "R", "steps": steps }));
    let store = Arc::new(open_store().await);
    let read = json!([{ "name": "q", "node": "read/q@1" }]);
    let write = json!([{ "name": "q", "node": "read/q@1" }, { "name": "w", "node": "read/w@1" }]);
    let (engine, _) = EngineBuilder::new()
        .node(node("read/q@1", DB_READ))
        .node(node("read/w@1", "db"))
        .workflow("workflows/read@1", workflow(read).unwrap())
        .workflow("workflows/read-write@1", workflow(write).unwrap())
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .build()
        .unwrap();
    for (id, run_id, journaled) in [
        ("workflows/read@1", "run_read_1", false),
        ("workflows/read-write@1", "run_read_2", true),
    ] {
        let opts = CallOptions {
            run_id: Some(run_id.to_owned()),
            ..CallOptions::default()
        };
        engine.call_with_options(id, json!({}), opts).await.unwrap();
        let run = store.get_run(run_id).await.unwrap();
        assert_eq!(run.is_some(), journaled, "{id}");
    }
}

/// The parent before and after an edit: the edit adds a step, and the child it calls switches
/// node, so any replay of the edit would call `plan/c@1`.
fn plan_workflows(edited: bool) -> [(&'static str, Workflow); 2] {
    let extra = if edited {
        json!([{ "name": "extra", "node": "plan/c@1" }])
    } else {
        json!([])
    };
    let mut steps = json!([
        { "name": "first", "node": "plan/a@1" },
        { "wait": { "for": "30s" } },
        { "name": "second", "node": "workflows/plan-child@1" }
    ]);
    steps
        .as_array_mut()
        .unwrap()
        .extend(extra.as_array().unwrap().clone());
    let child_node = if edited { "plan/c@1" } else { "plan/b@1" };
    let parent = json!({ "name": "Plan", "steps": steps });
    let child = json!({ "name": "PlanChild", "steps": [{ "name": "inner", "node": child_node }] });
    [
        ("workflows/plan@1", serde_json::from_value(parent).unwrap()),
        (
            "workflows/plan-child@1",
            serde_json::from_value(child).unwrap(),
        ),
    ]
}

/// Rule 7 of the BLOK Cloud plan (ADR 0022, P0-3): a run replays the plan it started with,
/// sub-workflows included; a node the plan needs and the code no longer has fails the run with
/// `plan_node_missing`; a run stored before plans existed takes the plan loaded now.
async fn assert_resume_replays_the_stored_plan<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let calls: [Arc<AtomicU32>; 3] = Default::default();
    let clock = Arc::new(FixedClock::new(500_000));
    let engine = |store: Arc<S>, edited: bool, with_b: bool| {
        let mut builder = EngineBuilder::new()
            .node(counting("plan/a@1", &calls[0]))
            .node(counting("plan/c@1", &calls[2]))
            .clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .journal(store);
        if with_b {
            builder = builder.node(counting("plan/b@1", &calls[1]));
        }
        for (id, wf) in plan_workflows(edited) {
            builder = builder.workflow(id, wf);
        }
        builder.build().unwrap().0
    };

    let store = Arc::new(open_store().await);
    let before = engine(Arc::clone(&store), false, true);
    for run_id in ["run_plan_1", "run_plan_2"] {
        let opts = CallOptions {
            run_id: Some(run_id.to_owned()),
            ..CallOptions::default()
        };
        let started = before.call_with_options("workflows/plan@1", json!({}), opts);
        let err = started.await.unwrap_err();
        assert_eq!(err.code, CODE_WORKFLOW_SUSPENDED);
    }
    let hash = store
        .get_run("run_plan_1")
        .await
        .unwrap()
        .unwrap()
        .plan_hash
        .unwrap();
    assert_eq!(before.plan_hash("workflows/plan@1"), Some(hash.as_str()));
    assert!(store.get_plan(&hash).await.unwrap().is_some());

    // The workflow and its child change; the suspended run finishes on the old plan.
    clock.advance_ms(31_000);
    let after = engine(Arc::clone(&store), true, true);
    assert_ne!(after.plan_hash("workflows/plan@1"), Some(hash.as_str()));
    let run_1 = after.resume_run("run_plan_1").await;
    assert!(run_1.is_ok(), "{run_1:?}");
    assert_eq!(
        calls[1].load(Ordering::SeqCst),
        1,
        "the old child ran plan/b@1"
    );
    assert_eq!(
        calls[2].load(Ordering::SeqCst),
        0,
        "nothing of the edit ran"
    );

    // `plan/b@1` is gone from the code: the old plan cannot run.
    let without_b = engine(Arc::clone(&store), true, false);
    let err = without_b.resume_run("run_plan_2").await.unwrap_err();
    assert_eq!(err.code, "plan_node_missing");
    let run_2 = store.get_run("run_plan_2").await.unwrap().unwrap();
    assert_eq!(run_2.status, RunStatus::Failed);

    // A run written before plans existed takes the plan loaded now, and keeps it.
    let legacy = RunRecord {
        run_id: "run_plan_legacy".to_owned(),
        workflow_id: "workflows/plan@1".to_owned(),
        plan_hash: None,
        status: RunStatus::Running,
        input: json!({}),
        auth: None,
        output: None,
        error: None,
        wakeup_step_key: None,
        wakeup_at_ms: None,
        run_key: None,
        parent_run_id: None,
        abandoned: None,
        retry_of: None,
        cancel: None,
        waited_ms: 0,
        created_at_ms: 1,
        updated_at_ms: 1,
        lease: RunLease::default(),
        facts: blok_engine::RunFacts::default(),
    };
    store.start_run(&legacy).await.unwrap();
    let err = after.resume_run("run_plan_legacy").await.unwrap_err();
    assert_eq!(err.code, CODE_WORKFLOW_SUSPENDED);
    let pinned = store
        .get_run("run_plan_legacy")
        .await
        .unwrap()
        .unwrap()
        .plan_hash;
    assert_eq!(pinned.as_deref(), after.plan_hash("workflows/plan@1"));
}

/// Counts its calls, sleeps `sleep_ms`, then waits until `open`: a step as long as a test wants.
struct GateNode {
    contract: NodeContract,
    calls: Arc<AtomicU32>,
    open: Arc<AtomicBool>,
    sleep_ms: u64,
}

#[async_trait]
impl NodeHandler for GateNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let count = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        tokio::time::sleep(Duration::from_millis(self.sleep_ms)).await;
        wait_until(|| self.open.load(Ordering::SeqCst)).await;
        Ok(json!({ "ok": true, "call": count }))
    }
}

fn gate(id: &str, calls: &Arc<AtomicU32>, open: &Arc<AtomicBool>, sleep_ms: u64) -> Arc<GateNode> {
    Arc::new(GateNode {
        contract: effect_contract(id, vec![]),
        calls: Arc::clone(calls),
        open: Arc::clone(open),
        sleep_ms,
    })
}

async fn wait_until(done: impl Fn() -> bool) {
    while !done() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

fn workflow_of(steps: &Value) -> Workflow {
    serde_json::from_value(json!({ "name": "Lease", "steps": steps })).unwrap()
}

fn run_opts(run_id: &str) -> CallOptions {
    CallOptions {
        run_id: Some(run_id.to_owned()),
        ..CallOptions::default()
    }
}

/// P0-4 (ADR 0022): the caller's process dies mid-step; once its lease expires, another engine
/// claims the run and finishes it. Clocks of these tests stay under 100 000 ms, below every
/// other test's rows, so a claim here only sees this test's runs.
async fn assert_orphaned_run_is_claimed_after_its_lease<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let calls = Arc::new(AtomicU32::new(0));
    let stall = Arc::new(AtomicBool::new(true));
    let clock = Arc::new(FixedClock::new(10_000));
    let engine = |store: S| {
        EngineBuilder::new()
            .node(Arc::new(StallOnceNode {
                contract: effect_contract("lease/stall@1", vec![]),
                calls: Arc::clone(&calls),
                stall: Arc::clone(&stall),
            }))
            .workflow(
                "workflows/lease-orphan@1",
                workflow_of(&json!([{ "name": "only", "node": "lease/stall@1" }])),
            )
            .clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .journal(Arc::new(store))
            .build()
            .unwrap()
            .0
    };
    let first = engine(open_store().await);
    let call = first.call_with_options(
        "workflows/lease-orphan@1",
        json!({}),
        run_opts("run_orphan_1"),
    );
    tokio::select! {
        out = call => panic!("the stalled run ended: {out:?}"),
        () = wait_until(|| calls.load(Ordering::SeqCst) == 1) => {}
    }
    drop(first);

    let second = engine(open_store().await);
    assert!(
        second.process_claimed(10).await.unwrap().is_empty(),
        "the lease still holds"
    );
    clock.advance_ms(RUN_LEASE_MS + 1);
    let done = second.process_claimed(10).await.unwrap();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].0, "run_orphan_1");
    assert!(done[0].1.is_ok(), "{:?}", done[0].1);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    let run = open_store()
        .await
        .get_run("run_orphan_1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run.status, RunStatus::Completed);
    assert_eq!(run.lease.generation, 2);
}

/// CORE-29: a queue job's replica dies mid-step after its handler saw `ctx.attempt` 1; the job,
/// delivered again, starts the same run again (`caller_retries`). The step runs on the run's
/// attempt 2 with the same step key, so a payment armed on attempt 1 is not sent again.
async fn assert_a_job_delivered_again_runs_its_next_attempt<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let seen: Seen = Arc::default();
    let clock = Arc::new(FixedClock::new(700_000));
    let node = |id: &str| {
        Arc::new(AttemptNode {
            contract: effect_contract(id, vec![]),
            seen: Arc::clone(&seen),
        })
    };
    let engine = |store: S| {
        EngineBuilder::new()
            .node(node("job/hold@1"))
            .node(node("job/pay@1"))
            .workflow(
                "workflows/job-pay@1",
                workflow_of(&json!([
                    { "name": "hold", "node": "job/hold@1" },
                    { "name": "pay", "node": "job/pay@1" }
                ])),
            )
            .clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .journal(Arc::new(store))
            .build()
            .unwrap()
            .0
    };
    let delivery = || CallOptions {
        caller_retries: Some(3),
        ..run_opts("job:pay_1")
    };
    let first = engine(open_store().await);
    let call = first.call_with_options("workflows/job-pay@1", json!({}), delivery());
    tokio::select! {
        out = call => panic!("the stalled run ended: {out:?}"),
        () = wait_until(|| seen.lock().unwrap().len() == 1) => {}
    }
    drop(first);

    clock.advance_ms(RUN_LEASE_MS + 1);
    let second = engine(open_store().await);
    let out = second
        .call_with_options("workflows/job-pay@1", json!({}), delivery())
        .await;
    assert!(out.is_ok(), "{out:?}");
    let seen = seen.lock().unwrap().clone();
    let [hold_1, hold_2, pay] = seen.as_slice() else {
        panic!("hold, hold again, then pay: {seen:?}");
    };
    assert_eq!((hold_1.0, hold_1.2), (1, 1), "{seen:?}");
    assert_eq!(
        hold_2.0, 2,
        "the job delivered again is attempt 2: {seen:?}"
    );
    assert!(hold_1.1.is_some(), "{seen:?}");
    assert_eq!(hold_1.1, hold_2.1, "the same step key: {seen:?}");
    assert_eq!(
        hold_2.2, 2,
        "hold started before the crash, so twice now: {seen:?}"
    );
    assert_eq!(
        (pay.0, pay.2),
        (2, 1),
        "pay, first reached on attempt 2, starts for the first time: {seen:?}"
    );
}

/// BLOK-267: a delivery that stopped without giving its run back (its job's claim was lost, or
/// the journal refused the release) leaves the run's lease live under this very engine. The same
/// engine delivering the job again must not go on in that generation: the step that started
/// would read `stepStarts` 1 a second time. It is refused like any held run, and once the lease
/// runs out the next delivery is a new attempt that counts the start.
async fn assert_a_job_delivered_again_under_its_own_lease_waits<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let seen: Seen = Arc::default();
    let clock = Arc::new(FixedClock::new(700_000));
    let (engine, _) = EngineBuilder::new()
        .node(Arc::new(AttemptNode {
            contract: effect_contract("job/send@1", vec![]),
            seen: Arc::clone(&seen),
        }))
        .workflow(
            "workflows/job-send@1",
            workflow_of(&json!([{ "name": "send", "node": "job/send@1" }])),
        )
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .journal(Arc::new(open_store().await))
        .build()
        .unwrap();
    let delivery = || CallOptions {
        caller_retries: Some(3),
        ..run_opts("job:send_again")
    };
    let call = engine.call_with_options("workflows/job-send@1", json!({}), delivery());
    tokio::select! {
        out = call => panic!("the stalled run ended: {out:?}"),
        () = wait_until(|| seen.lock().unwrap().len() == 1) => {}
    }

    clock.advance_ms(1);
    let held = engine
        .call_with_options("workflows/job-send@1", json!({}), delivery())
        .await;
    let code = held.as_ref().map_err(|err| err.code.clone());
    assert_eq!(code, Err(CODE_LEASE_LOST.to_owned()), "{held:?}");
    assert_eq!(
        seen.lock().unwrap().len(),
        1,
        "nothing ran under the old lease"
    );

    clock.advance_ms(RUN_LEASE_MS + 1);
    let out = engine
        .call_with_options("workflows/job-send@1", json!({}), delivery())
        .await;
    assert!(out.is_ok(), "{out:?}");
    let seen = seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 2, "{seen:?}");
    assert_eq!(
        (seen[1].0, seen[1].2),
        (2, 2),
        "attempt 2 of a step that started before: {seen:?}"
    );
}

/// The lease of the live run below. A run whose renewal takes over half of it stops, as it should,
/// so it leaves a loaded database a second to answer.
const LIVE_LEASE_MS: u64 = 2_000;

/// P0-4: a run longer than its lease renews it, so no other engine claims it while it runs, and
/// neither does its own, right after a computer that slept wakes up (BLOK-765).
async fn assert_a_live_run_keeps_its_lease<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let calls = Arc::new(AtomicU32::new(0));
    let open = Arc::new(AtomicBool::new(false));
    let clock = Arc::new(FixedClock::new(20_000));
    let engine = |store: S| {
        EngineBuilder::new()
            .node(gate("lease/gate@1", &calls, &open, 0))
            .workflow(
                "workflows/lease-live@1",
                workflow_of(&json!([{ "name": "only", "node": "lease/gate@1" }])),
            )
            .clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .journal(Arc::new(store))
            .run_lease_ms(LIVE_LEASE_MS)
            .build()
            .unwrap()
            .0
    };
    let holder = engine(open_store().await);
    let other = engine(open_store().await);
    let run = holder.call_with_options("workflows/lease-live@1", json!({}), run_opts("run_live_1"));
    let check = async {
        wait_until(|| calls.load(Ordering::SeqCst) == 1).await;
        // By the clock the lease is long gone; the holder renews it every third of it.
        clock.advance_ms(5_000);
        let mut stolen = holder.claim_runs(10).await.unwrap();
        tokio::time::sleep(Duration::from_millis(LIVE_LEASE_MS * 2 / 3)).await;
        stolen.extend(other.claim_runs(10).await.unwrap());
        open.store(true, Ordering::SeqCst);
        stolen
    };
    let (out, stolen) = tokio::join!(run, check);
    assert!(out.is_ok(), "{out:?}");
    assert!(stolen.is_empty(), "a live run was claimed: {stolen:?}");
}

/// P0-4: two engines claiming the same due runs in a loop never run one twice.
async fn assert_two_engines_never_claim_the_same_run<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let calls = Arc::new(AtomicU32::new(0));
    let clock = Arc::new(FixedClock::new(40_000));
    let engine = |store: S| {
        EngineBuilder::new()
            .node(counting("lease/after@1", &calls))
            .workflow(
                "workflows/lease-pair@1",
                workflow_of(&json!([
                    { "wait": { "for": "1s" } },
                    { "name": "after", "node": "lease/after@1" }
                ])),
            )
            .clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .journal(Arc::new(store))
            .build()
            .unwrap()
            .0
    };
    let (a, b) = (engine(open_store().await), engine(open_store().await));
    for i in 0..20 {
        let opts = run_opts(&format!("run_pair_{i}"));
        let started = a.call_with_options("workflows/lease-pair@1", json!({}), opts);
        assert_eq!(started.await.unwrap_err().code, CODE_WORKFLOW_SUSPENDED);
    }
    clock.advance_ms(2_000);
    let (ran_a, ran_b) = tokio::join!(drain_claims(&a), drain_claims(&b));
    assert_eq!(ran_a + ran_b, 20);
    assert_eq!(calls.load(Ordering::SeqCst), 20);
    let store = open_store().await;
    for i in 0..20 {
        let run = store
            .get_run(&format!("run_pair_{i}"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            (run.status, run.lease.generation),
            (RunStatus::Completed, 2)
        );
    }
}

/// Processes claimed runs, 3 at a time, until none is due; returns how many it ran.
async fn drain_claims(engine: &blok_engine::Engine) -> usize {
    let mut ran = 0;
    loop {
        let done = engine.process_claimed(3).await.unwrap();
        if done.is_empty() {
            return ran;
        }
        assert!(done.iter().all(|(_, out)| out.is_ok()), "{done:?}");
        ran += done.len();
    }
}

/// Fails with each scripted code in turn, then succeeds; keeps the `ctx.stepStarts` of each call.
struct ScriptedNode {
    contract: NodeContract,
    codes: Vec<&'static str>,
    seen: Arc<Mutex<Vec<u32>>>,
}

#[async_trait]
impl NodeHandler for ScriptedNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let call = {
            let mut seen = self.seen.lock().unwrap();
            seen.push(ctx.step_starts);
            seen.len()
        };
        match self.codes.get(call - 1) {
            Some(code) => {
                Err(BlokError::business(*code, *code, &self.contract.id).with_retryable(true))
            }
            None => Ok(json!({ "ok": true, "call": call })),
        }
    }
}

/// Runs `node` as the only step of a durable run until it ends, each retry on a claim of its own.
async fn run_until_it_ends<S: RunJournal + 'static>(
    store: S,
    builder: EngineBuilder,
    steps: &Value,
    run_id: &str,
) -> RunRecord {
    let clock = Arc::new(FixedClock::new(900_000));
    let store = Arc::new(store);
    let (engine, _) = builder
        .workflow("workflows/refused@1", workflow_of(steps))
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .build()
        .unwrap();
    let _ = engine
        .call_with_options("workflows/refused@1", json!({}), run_opts(run_id))
        .await;
    for _ in 0..6 {
        clock.advance_ms(3_600_000);
        engine.process_claimed(10).await.unwrap();
    }
    store.get_run(run_id).await.unwrap().unwrap()
}

/// BLOK-259: a start that ended with an error in the contract's `nothingDone` is not counted in
/// `ctx.stepStarts`; a start that ended any other way is, for ever.
async fn assert_a_refused_start_is_not_a_start<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let codes = vec!["rate_limited", "upstream_down", "rate_limited"];
    for (nothing_done, expected) in [
        (vec!["rate_limited".to_owned()], vec![1, 1, 2, 2]),
        (Vec::new(), vec![1, 2, 3, 4]),
    ] {
        let mut contract = effect_contract("chat/send@1", vec!["rate_limited", "upstream_down"]);
        contract.retryable = contract.errors.clone();
        contract.nothing_done.clone_from(&nothing_done);
        let seen: Arc<Mutex<Vec<u32>>> = Arc::default();
        let builder = EngineBuilder::new().node(Arc::new(ScriptedNode {
            contract,
            codes: codes.clone(),
            seen: Arc::clone(&seen),
        }));
        let steps = json!([{ "name": "send", "node": "chat/send@1" }]);
        let run_id = format!("run_refused_{}", nothing_done.len());
        let run = run_until_it_ends(open_store().await, builder, &steps, &run_id).await;
        assert_eq!(run.status, RunStatus::Completed, "{run:?}");
        assert_eq!(*seen.lock().unwrap(), expected, "{nothing_done:?}");
    }
}

/// Refuses the calls whose number (from 1) it lists before the handler runs, as a spent budget
/// does, asking to wait two hours.
struct RefusingLayer {
    refused: Vec<u32>,
    calls: AtomicU32,
}

#[async_trait]
impl StepLayer for RefusingLayer {
    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if !self.refused.contains(&call) {
            return next.run(req).await;
        }
        let error = BlokError::business("rate_limited", "the budget is spent", "host")
            .with_retryable(true)
            .with_retry_after_ms(7_200_000);
        Err(StepFailure { error, attempts: 0 })
    }
}

/// BLOK-261: a start the host stopped before the handler was called is not counted, whatever the
/// contract lists; a start whose handler ran and failed stays counted through later refusals.
/// BLOK-262: the retry of a refusal that asked to wait is not claimed before that.
async fn assert_a_start_the_host_refused_is_not_a_start<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let mut contract = effect_contract("chat/post@1", vec!["upstream_down"]);
    contract.retryable = contract.errors.clone();
    let seen: Arc<Mutex<Vec<u32>>> = Arc::default();
    let builder = EngineBuilder::new()
        .node(Arc::new(ScriptedNode {
            contract,
            codes: vec!["upstream_down"],
            seen: Arc::clone(&seen),
        }))
        .layer(Arc::new(RefusingLayer {
            refused: vec![1, 3],
            calls: AtomicU32::new(0),
        }));
    let steps = json!([{ "name": "post", "node": "chat/post@1" }]);
    // Refused, ran and failed, refused, ran: the claims an hour apart that came before a
    // refusal's two hours were over found nothing to run, so the run ends on its fourth attempt.
    let run = run_until_it_ends(open_store().await, builder, &steps, "run_host_refused").await;
    assert_eq!(
        (run.status, run.lease.attempt),
        (RunStatus::Completed, 4),
        "{run:?}"
    );
    assert_eq!(*seen.lock().unwrap(), vec![1, 2]);
}

/// Answers each request with the next scripted reply.
struct ScriptedHttp {
    replies: Mutex<Vec<Result<u16, HttpFault>>>,
    sent: AtomicU32,
}

#[async_trait]
impl HttpClient for ScriptedHttp {
    async fn send(&self, _call: HttpCall) -> Result<HttpReply, HttpFault> {
        self.sent.fetch_add(1, Ordering::SeqCst);
        let status = self.replies.lock().unwrap().remove(0)?;
        Ok(HttpReply {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        })
    }
}

/// BLOK-259: a POST with no idempotency key that was refused with a 429, or never left, goes out
/// again on the retry; one that was lost never does.
async fn assert_a_refused_request_is_sent_again<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let steps = json!([{ "name": "send", "node": "http/request@1",
        "inputs": { "method": "POST", "url": "https://x.test/messages", "body": { "text": "hi" } } }]);
    let never_left = || Err(HttpFault::NotSent("refused".to_owned()));
    let lost = Err(HttpFault::Lost("timeout".to_owned()));
    for (name, replies, sent, status) in [
        (
            "sent",
            vec![Ok(429), never_left(), Ok(200)],
            3,
            RunStatus::Completed,
        ),
        ("lost", vec![Ok(429), lost, Ok(200)], 2, RunStatus::Failed),
    ] {
        let client = Arc::new(ScriptedHttp {
            replies: Mutex::new(replies),
            sent: AtomicU32::new(0),
        });
        let builder = EngineBuilder::new().http(Arc::clone(&client) as Arc<dyn HttpClient>);
        let run_id = format!("run_request_{name}");
        let run = run_until_it_ends(open_store().await, builder, &steps, &run_id).await;
        assert_eq!(
            (run.status, client.sent.load(Ordering::SeqCst)),
            (status, sent),
            "{name}: {run:?}"
        );
    }
}

/// P0-4: claimed runs execute at once, not one after another.
async fn assert_claimed_runs_execute_concurrently<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let calls = Arc::new(AtomicU32::new(0));
    let open = Arc::new(AtomicBool::new(true));
    let clock = Arc::new(FixedClock::new(60_000));
    let engine = EngineBuilder::new()
        .node(gate("lease/slow@1", &calls, &open, 200))
        .workflow(
            "workflows/lease-slow@1",
            workflow_of(&json!([
                { "wait": { "for": "1s" } },
                { "name": "slow", "node": "lease/slow@1" }
            ])),
        )
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .journal(Arc::new(open_store().await))
        .build()
        .unwrap()
        .0;
    for i in 0..5 {
        let started = engine.call_with_options(
            "workflows/lease-slow@1",
            json!({}),
            run_opts(&format!("run_slow_{i}")),
        );
        assert_eq!(started.await.unwrap_err().code, CODE_WORKFLOW_SUSPENDED);
    }
    clock.advance_ms(2_000);
    let started = std::time::Instant::now();
    let done = engine.process_claimed(10).await.unwrap();
    let took = started.elapsed();
    assert_eq!(done.len(), 5);
    assert!(done.iter().all(|(_, out)| out.is_ok()), "{done:?}");
    eprintln!(
        "5 claimed runs of a 200 ms step took {} ms",
        took.as_millis()
    );
    assert!(
        took < Duration::from_millis(700),
        "5 runs of 200 ms took {took:?}: one after another"
    );
}

/// Fails with a retryable timeout until its `fails` are used up.
struct FlakyNode {
    contract: NodeContract,
    calls: Arc<AtomicU32>,
    fails: u32,
}

#[async_trait]
impl NodeHandler for FlakyNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if call <= self.fails {
            return Err(BlokError::timeout(&self.contract.id));
        }
        Ok(json!({ "ok": true, "call": call }))
    }
}

/// BLOK-179: a contract's `"retries": 0` says "never retry": its first retryable error fails the
/// run at once instead of the five attempts an unset `retries` gets.
async fn assert_retries_zero_never_retries<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let calls = Arc::new(AtomicU32::new(0));
    let store = Arc::new(open_store().await);
    let mut contract = effect_contract("retry/never@1", vec![]);
    contract.retries = Some(0);
    let flaky = FlakyNode {
        contract,
        calls: Arc::clone(&calls),
        fails: 1,
    };
    let engine = EngineBuilder::new()
        .node(Arc::new(flaky))
        .workflow(
            "workflows/never@1",
            workflow_of(&json!([{ "name": "flaky", "node": "retry/never@1" }])),
        )
        .clock(Arc::new(FixedClock::new(80_000)) as Arc<dyn Clock>)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .build()
        .unwrap()
        .0;
    let started = engine.call_with_options("workflows/never@1", json!({}), run_opts("run_never"));
    let err = started.await.unwrap_err();
    assert_eq!(err.code, "timeout", "{err:?}");
    let run = store.get_run("run_never").await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

/// P0-7 (ADR 0022): a retryable step error releases the run instead of failing it; the claim
/// retries it after a backoff that grows, and the third attempt finishes it.
async fn assert_retryable_errors_retry_with_backoff<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let calls = Arc::new(AtomicU32::new(0));
    let clock = Arc::new(FixedClock::new(80_000));
    let store = Arc::new(open_store().await);
    let flaky = FlakyNode {
        contract: effect_contract("retry/flaky@1", vec![]),
        calls: Arc::clone(&calls),
        fails: 2,
    };
    let engine = EngineBuilder::new()
        .node(Arc::new(flaky))
        .workflow(
            "workflows/retry@1",
            workflow_of(&json!([{ "name": "flaky", "node": "retry/flaky@1" }])),
        )
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .build()
        .unwrap()
        .0;
    let started = engine.call_with_options("workflows/retry@1", json!({}), run_opts("run_retry"));
    // The caller hears that the run will still finish (ADR 0027), so it never starts it again.
    let err = started.await.unwrap_err();
    assert!(err.retryable);
    assert_eq!(err.code, CODE_RUN_RETRYING);
    let details = err.extra.and_then(|extra| extra.details);
    assert_eq!(
        details,
        Some(json!({ "runId": "run_retry", "cause": "timeout" }))
    );
    let mut gaps = Vec::new();
    for attempt in 1..=2 {
        let run = store.get_run("run_retry").await.unwrap().unwrap();
        assert_eq!(
            run.status,
            RunStatus::Running,
            "attempt {attempt} did not fail the run"
        );
        assert_eq!((run.lease.attempt, run.lease.owner), (attempt, None));
        let next = run.lease.next_at_ms.unwrap();
        gaps.push(next - clock.now_ms());
        assert_eq!(engine.claim_runs(10).await.unwrap(), vec![], "not due yet");
        clock.advance_ms(next - clock.now_ms());
        let done = engine.process_claimed(10).await.unwrap();
        assert_eq!(done.len(), 1);
    }
    let run = store.get_run("run_retry").await.unwrap().unwrap();
    assert_eq!((run.status, run.lease.attempt), (RunStatus::Completed, 3));
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    // Backoff of attempt n: 2^n s × random(0.5..1).
    assert!((1_000..2_000).contains(&gaps[0]), "gaps {gaps:?}");
    assert!((2_000..4_000).contains(&gaps[1]), "gaps {gaps:?}");
}

/// P0-8 (ADR 0022): waits record their target once and re-check it on replay; the run wakes at
/// the earliest pending target. Two parallel waits of 1 s and 5 s each pass at their own time,
/// and an `each` whose five items all suspend starts all five.
async fn assert_waits_resume_at_their_own_time<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let (after, started) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
    let clock = Arc::new(FixedClock::new(90_000));
    let store = Arc::new(open_store().await);
    let engine = EngineBuilder::new()
        .node(counting("wait/after@1", &after))
        .node(counting("wait/item@1", &started))
        .workflow(
            "workflows/two-waits@1",
            workflow_of(&json!([
                { "parallel": [
                    { "name": "short", "wait": { "for": "1s" } },
                    { "name": "long", "wait": { "for": "5s" } }
                ] },
                { "name": "after", "node": "wait/after@1" }
            ])),
        )
        .workflow(
            "workflows/item@1",
            workflow_of(&json!([
                { "name": "begin", "node": "wait/item@1" },
                { "wait": { "for": "1s" } }
            ])),
        )
        .workflow(
            "workflows/fan@1",
            workflow_of(&json!([
                { "name": "fan", "node": "workflows/item@1", "each": "${request.body.items}" }
            ])),
        )
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .build()
        .unwrap()
        .0;
    let next_at = |run_id: &'static str| {
        let store = Arc::clone(&store);
        async move {
            let run = store.get_run(run_id).await.unwrap().unwrap();
            (run.status, run.lease.next_at_ms)
        }
    };
    let call = engine.call_with_options("workflows/two-waits@1", json!({}), run_opts("run_waits"));
    let err = call.await.unwrap_err();
    assert_eq!(err.code, CODE_WORKFLOW_SUSPENDED, "{err:?}");
    assert_eq!(
        next_at("run_waits").await,
        (RunStatus::Waiting, Some(91_000))
    );
    clock.advance_ms(1_000);
    engine.process_claimed(10).await.unwrap();
    // `short` passed; `long` kept the target it recorded at 90 000 instead of starting again.
    assert_eq!(
        next_at("run_waits").await,
        (RunStatus::Waiting, Some(95_000))
    );
    assert_eq!(after.load(Ordering::SeqCst), 0);
    clock.advance_ms(4_000);
    engine.process_claimed(10).await.unwrap();
    assert_eq!(next_at("run_waits").await.0, RunStatus::Completed);
    assert_eq!(after.load(Ordering::SeqCst), 1);

    let body = json!({ "body": { "items": [1, 2, 3, 4, 5] } });
    let call = engine.call_with_options("workflows/fan@1", body, run_opts("run_fan"));
    assert_eq!(call.await.unwrap_err().code, CODE_WORKFLOW_SUSPENDED);
    assert_eq!(
        started.load(Ordering::SeqCst),
        5,
        "a suspended item stopped its siblings"
    );
    assert_eq!(next_at("run_fan").await, (RunStatus::Waiting, Some(96_000)));
    clock.advance_ms(1_000);
    let done = engine.process_claimed(10).await.unwrap();
    assert!(done.iter().all(|(_, out)| out.is_ok()), "{done:?}");
    assert_eq!(next_at("run_fan").await.0, RunStatus::Completed);
    assert_eq!(started.load(Ordering::SeqCst), 5);
}

/// P0-9 (ADR 0022): `wait: {event}` takes a signal sent by id, by key (`run/signal@1`) or while
/// a step still runs; a signal sent twice with one dedupe key counts once.
async fn assert_signals_reach_waiting_runs<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let (calls, open) = (
        Arc::new(AtomicU32::new(0)),
        Arc::new(AtomicBool::new(false)),
    );
    let clock = Arc::new(FixedClock::new(97_000));
    let store = Arc::new(open_store().await);
    let wf = |steps: Value| -> Workflow {
        serde_json::from_value(json!({ "name": "Signal", "steps": steps, "result": "${paid}" }))
            .unwrap()
    };
    let paid = json!({ "name": "paid", "wait": { "event": "paid" } });
    let engine = Arc::new(
        EngineBuilder::new()
            .node(gate("signal/work@1", &calls, &open, 0))
            .workflow(
                "workflows/work-then-wait@1",
                wf(json!([{ "name": "work", "node": "signal/work@1" }, paid])),
            )
            .workflow("workflows/wait@1", wf(json!([paid])))
            .workflow(
                "workflows/wait-twice@1",
                wf(json!([{ "name": "first", "wait": { "event": "paid" } }, paid])),
            )
            .workflow(
                "workflows/notify@1",
                workflow_of(
                    &json!([{ "name": "notify", "node": "run/signal@1", "inputs": {
                    "key": "order-1", "name": "paid", "payload": { "amount": 7 }
                } }]),
                ),
            )
            .clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .build()
            .unwrap()
            .0,
    );
    let amount = |out: &Value| out["payload"]["amount"].as_i64();

    // Sent while `work` runs: the wait finds it and the run never suspends.
    let running = Arc::clone(&engine);
    let call = tokio::spawn(async move {
        let opts = run_opts("run_sig_mid");
        running
            .call_with_options("workflows/work-then-wait@1", json!({}), opts)
            .await
    });
    wait_until(|| calls.load(Ordering::SeqCst) == 1).await;
    let mid = SignalTarget::Run("run_sig_mid".to_owned());
    engine
        .signal(&mid, "paid", &json!({ "amount": 5 }), None)
        .await
        .unwrap();
    open.store(true, Ordering::SeqCst);
    assert_eq!(amount(&call.await.unwrap().unwrap()), Some(5));

    // The same dedupe key twice: the first wait takes it, the second still waits.
    let call =
        engine.call_with_options("workflows/wait-twice@1", json!({}), run_opts("run_sig_dup"));
    assert_eq!(call.await.unwrap_err().code, CODE_WORKFLOW_SUSPENDED);
    let run = |id: &'static str| {
        let store = Arc::clone(&store);
        async move { store.get_run(id).await.unwrap().unwrap() }
    };
    assert_eq!(
        run("run_sig_dup").await.lease.next_at_ms,
        None,
        "an event wait has no wake-up"
    );
    let dup = SignalTarget::Run("run_sig_dup".to_owned());
    for amount in [1, 2] {
        let payload = json!({ "amount": amount });
        engine
            .signal(&dup, "paid", &payload, Some("dup-1"))
            .await
            .unwrap();
    }
    assert_eq!(
        run("run_sig_dup").await.lease.next_at_ms,
        Some(97_000),
        "the signal woke it"
    );
    engine.process_claimed(10).await.unwrap();
    let after = run("run_sig_dup").await;
    assert_eq!(
        after.status,
        RunStatus::Waiting,
        "the duplicate was taken by the second wait"
    );
    assert_eq!(after.wakeup_step_key.as_deref(), Some("paid"));

    // By key, from another run's `run/signal@1` step; the key is free again once the run ends.
    let keyed = |id: &str| CallOptions {
        run_key: Some("order-1".to_owned()),
        ..run_opts(id)
    };
    let call = engine.call_with_options("workflows/wait@1", json!({}), keyed("run_sig_key"));
    assert_eq!(call.await.unwrap_err().code, CODE_WORKFLOW_SUSPENDED);
    let busy = engine.call_with_options("workflows/wait@1", json!({}), keyed("run_sig_key_2"));
    assert_eq!(busy.await.unwrap_err().code, CODE_RUN_KEY_BUSY);
    let sent = engine.call_with_options("workflows/notify@1", json!({}), run_opts("run_sig_send"));
    assert_eq!(sent.await.unwrap(), json!({ "run": "run_sig_key" }));
    let done = engine.process_claimed(10).await.unwrap();
    assert_eq!(done.len(), 1, "{done:?}");
    assert_eq!(done[0].1.as_ref().ok().and_then(amount), Some(7));
    let again = engine.call_with_options("workflows/wait@1", json!({}), keyed("run_sig_key_3"));
    assert_eq!(again.await.unwrap_err().code, CODE_WORKFLOW_SUSPENDED);
}

/// P0-9: a suspension is a compare-and-set. A signal that came while the run was still running
/// makes the suspension wake the run at once; one for another event does not.
async fn assert_a_suspension_sees_a_signal_that_came_first<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let store = open_store().await;
    let start = |run_id: &str| RunRecord {
        run_id: run_id.to_owned(),
        workflow_id: "workflows/cas@1".to_owned(),
        plan_hash: None,
        status: RunStatus::Running,
        input: json!({}),
        auth: None,
        output: None,
        error: None,
        wakeup_step_key: None,
        wakeup_at_ms: None,
        run_key: Some(format!("key_{run_id}")),
        parent_run_id: None,
        abandoned: None,
        retry_of: None,
        cancel: None,
        waited_ms: 0,
        created_at_ms: 98_000,
        updated_at_ms: 98_000,
        lease: RunLease {
            owner: Some("w1".to_owned()),
            generation: 1,
            attempt: 1,
            lease_until_ms: Some(128_000),
            next_at_ms: None,
        },
        facts: blok_engine::RunFacts::default(),
    };
    for (run_id, awaited, woken) in [
        ("run_cas_go", "go", Some(98_500)),
        ("run_cas_other", "other", None),
    ] {
        let lease = store.start_run(&start(run_id)).await.unwrap();
        let fence = Fence {
            run_id: run_id.to_owned(),
            generation: lease.generation,
        };
        let target = SignalTarget::Run(run_id.to_owned());
        store
            .signal(&target, "go", &json!(1), "s1", 98_100)
            .await
            .unwrap();
        assert_eq!(
            store
                .get_run(run_id)
                .await
                .unwrap()
                .unwrap()
                .lease
                .next_at_ms,
            None
        );
        let events = [awaited.to_owned()];
        store
            .schedule_wakeup(&fence, "wait", None, 98_500, &events)
            .await
            .unwrap();
        let run = store.get_run(run_id).await.unwrap().unwrap();
        assert_eq!(
            (run.status, run.lease.next_at_ms),
            (RunStatus::Waiting, woken),
            "{run_id}"
        );
        // Once the run has ended: a signal it holds, sent again, was taken; a new one is refused.
        let done = store
            .complete_run(&fence, RunStatus::Completed, None, None, 98_550)
            .await;
        done.unwrap();
        for target in [target, SignalTarget::Key(format!("key_{run_id}"))] {
            let again = store.signal(&target, "go", &json!(1), "s1", 98_560).await;
            assert_eq!(again.unwrap(), run_id, "{target:?}");
            let new = store.signal(&target, "go", &json!(1), "s9", 98_570).await;
            assert_eq!(new.unwrap_err().code, blok_engine::CODE_RUN_NOT_FOUND);
        }
    }
    // By key, a later run of the key that never held the signal does not hide the one that did.
    let key = SignalTarget::Key("key_run_cas_go".to_owned());
    let later = RunRecord {
        run_key: Some("key_run_cas_go".to_owned()),
        created_at_ms: 98_580,
        ..start("run_cas_later")
    };
    let lease = store.start_run(&later).await.unwrap();
    let fence = Fence {
        run_id: "run_cas_later".to_owned(),
        generation: lease.generation,
    };
    // While the later run is open: the earlier run's signal, sent again, is not given to it.
    let again = store.signal(&key, "go", &json!(1), "s1", 98_581).await;
    assert_eq!(again.unwrap(), "run_cas_go");
    let none = store.take_signal(&fence, "go", "wait").await.unwrap();
    assert_eq!(none, None);
    store
        .signal(&key, "go", &json!(1), "s2", 98_581)
        .await
        .unwrap();
    // The Studio reads which wait took which signal (ADR 0073); one no wait took is not there.
    assert_eq!(store.taken_signals("run_cas_later").await.unwrap(), []);
    let taken = store.take_signal(&fence, "go", "wait").await.unwrap();
    let listed = store.taken_signals("run_cas_later").await.unwrap();
    assert_eq!(listed, [("wait".to_owned(), taken.unwrap())]);
    store
        .complete_run(&fence, RunStatus::Completed, None, None, 98_590)
        .await
        .unwrap();
    for (dedupe, run_id) in [("s1", "run_cas_go"), ("s2", "run_cas_later")] {
        let again = store.signal(&key, "go", &json!(1), dedupe, 98_595).await;
        assert_eq!(again.unwrap(), run_id);
    }
    let gone = SignalTarget::Key("no-such-key".to_owned());
    let err = store
        .signal(&gone, "go", &json!(1), "s2", 98_600)
        .await
        .unwrap_err();
    assert_eq!(err.code, blok_engine::CODE_RUN_NOT_FOUND);
}

/// ADR 0035: a workflow called as a step runs in its caller's run. After a crash in the child,
/// the resumed run takes the child's finished steps from the journal; the child never undoes them
/// itself. When the run fails for good, its top workflow undoes the child's steps with its own.
async fn assert_a_sub_workflow_step_resumes_and_undoes_with_its_run<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let calls: [Arc<AtomicU32>; 4] = Default::default();
    let crash = Arc::new(AtomicBool::new(true));
    let child = workflow_of(&json!([
        { "name": "reserve", "node": "sub/reserve@1",
          "undo": [{ "name": "release", "node": "sub/release@1" }] },
        { "name": "charge", "node": "sub/charge@1" }
    ]));
    let parent = |last: &str| {
        workflow_of(&json!([
            { "name": "pay", "node": "workflows/sub-child@1" },
            { "name": "last", "node": last }
        ]))
    };
    let engine = |store: Arc<S>| {
        let charge = Arc::new(Flaky {
            contract: {
                let mut c = effect_contract("sub/charge@1", vec!["psp_down"]);
                c.retryable = vec!["psp_down".to_owned()];
                c
            },
            calls: Arc::clone(&calls[2]),
            down: Arc::clone(&crash),
        });
        let declined = Arc::new(CountingNode {
            contract: effect_contract("sub/declined@1", vec!["declined"]),
            calls: Arc::clone(&calls[3]),
            fail_once: None,
            always_business_err: Some("declined"),
            log_tag: None,
        });
        EngineBuilder::new()
            .node(counting("sub/reserve@1", &calls[0]))
            .node(counting("sub/release@1", &calls[1]))
            .node(charge)
            .node(declined)
            .node(counting("sub/done@1", &calls[3]))
            .workflow("workflows/sub-child@1", child.clone())
            .workflow("workflows/sub-ok@1", parent("sub/done@1"))
            .workflow("workflows/sub-declined@1", parent("sub/declined@1"))
            .journal(store as Arc<dyn RunJournal>)
            .build()
            .unwrap()
            .0
    };
    let count = |i: usize| calls[i].load(Ordering::SeqCst);

    {
        let store = Arc::new(open_store().await);
        let engine = engine(Arc::clone(&store));
        let call = engine.call_with_options("workflows/sub-ok@1", json!({}), run_opts("run_sub_1"));
        assert_eq!(call.await.unwrap_err().code, CODE_RUN_RETRYING);
        let run = store.get_run("run_sub_1").await.unwrap().unwrap();
        assert_eq!(
            run.status,
            RunStatus::Running,
            "released for a retry, not undone"
        );
        assert_eq!(count(1), 0, "the child left its undo to the run");
    }
    {
        let store = Arc::new(open_store().await);
        let engine = engine(Arc::clone(&store));
        let out = engine.resume_run("run_sub_1").await.unwrap();
        assert_eq!(out, json!({ "ok": true, "call": 1 }));
        assert_eq!(
            (count(0), count(1), count(2)),
            (1, 0, 2),
            "reserve ran once"
        );
        let run = store.get_run("run_sub_1").await.unwrap().unwrap();
        assert_eq!(run.status, RunStatus::Completed);
        let reserve = store.get_step("run_sub_1", "pay:reserve").await.unwrap();
        assert!(
            reserve.is_some(),
            "the child's steps are keyed under the calling step"
        );
    }

    let store = Arc::new(open_store().await);
    let engine = engine(Arc::clone(&store));
    let opts = run_opts("run_sub_2");
    let err = engine.call_with_options("workflows/sub-declined@1", json!({}), opts);
    assert_eq!(err.await.unwrap_err().code, "declined");
    assert_eq!(count(1), 1, "the run undid the child's reserve");
    let run = store.get_run("run_sub_2").await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Compensated);
    let undos = store.list_undos("run_sub_2").await.unwrap();
    assert!(
        undos.iter().any(|u| u.step_key == "pay:reserve"),
        "{undos:?}"
    );
}

/// Fails with its retryable `psp_down` while `down` is set, which the first call clears.
struct Flaky {
    contract: NodeContract,
    calls: Arc<AtomicU32>,
    down: Arc<AtomicBool>,
}

#[async_trait]
impl NodeHandler for Flaky {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let count = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if self.down.swap(false, Ordering::SeqCst) {
            return Err(ctx.fail("psp_down", "the PSP is down"));
        }
        Ok(json!({ "ok": true, "call": count }))
    }
}

/// CLOUD-33: a parent fans out to 10 child runs (`run/start@1` with `each`, concurrency 10) and
/// its engine dies once they started. Another engine runs every child once, each child's end
/// wakes the parent, and the parent ends with every child's output; a replay starts no child twice.
async fn assert_child_runs_fan_out_and_survive_a_crash<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let (calls, open) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(true)));
    let clock = Arc::new(FixedClock::new(99_000));
    let store = Arc::new(open_store().await);
    let engine = || {
        EngineBuilder::new()
            .node(gate("kid/work@1", &calls, &open, 0))
            .workflow(
                "workflows/fan@1",
                serde_json::from_value(json!({ "name": "Fan", "result": "${kids}", "steps": [
                    { "name": "kids", "node": "run/start@1", "each": "${request.body.items}",
                      "concurrency": 10, "inputs": {
                        "workflow": "workflows/kid@1", "input": { "n": "${item}" } } }
                ] }))
                .unwrap(),
            )
            .workflow(
                "workflows/kid@1",
                serde_json::from_value(json!({ "name": "Kid", "result": "${work}", "steps": [
                    { "name": "work", "node": "kid/work@1" }
                ] }))
                .unwrap(),
            )
            .clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .build()
            .unwrap()
            .0
    };
    let items: Vec<u32> = (1..=10).collect();
    let first = engine();
    let call = first.call_with_options(
        "workflows/fan@1",
        json!({ "body": { "items": items } }),
        run_opts("run_fan_parent"),
    );
    let err = call.await.unwrap_err();
    assert_eq!(err.code, CODE_WORKFLOW_SUSPENDED, "{err:?}");
    drop(first);
    let kid = |i: u32| format!("run_fan_parent:kids[{}]", i - 1);
    for i in &items {
        let child = store.get_run(&kid(*i)).await.unwrap().unwrap();
        assert_eq!(child.parent_run_id.as_deref(), Some("run_fan_parent"));
        assert_eq!(child.input, json!({ "body": { "n": i } }));
    }

    let second = engine();
    // A replay while the children still run starts none again.
    let replay = second.resume_run("run_fan_parent").await.unwrap_err();
    assert_eq!(replay.code, CODE_WORKFLOW_SUSPENDED);
    let mut rounds = 0;
    let parent = loop {
        second.process_claimed(50).await.unwrap();
        let parent = store.get_run("run_fan_parent").await.unwrap().unwrap();
        rounds += 1;
        if parent.status == RunStatus::Completed || rounds == 5 {
            break parent;
        }
    };
    assert_eq!(parent.status, RunStatus::Completed, "{parent:?}");
    assert_eq!(calls.load(Ordering::SeqCst), 10, "each child ran once");
    let outputs = parent.output.unwrap();
    assert_eq!(outputs.as_array().map(Vec::len), Some(10));
    assert_eq!(outputs[3]["runId"], json!(kid(4)));
    assert_eq!(outputs[3]["status"], json!("completed"));
    assert_eq!(outputs[3]["output"]["ok"], json!(true));
}

/// CLOUD-33: a second child on a key an open run holds waits as `queued` and runs once the
/// first ends; `onBusy: skip` starts none.
async fn assert_child_runs_queue_on_a_busy_key<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let clock = Arc::new(FixedClock::new(99_500));
    let store = Arc::new(open_store().await);
    let start = |on_busy: &str| -> Workflow {
        serde_json::from_value(json!({ "name": "Start", "result": "${child}", "steps": [
            { "name": "child", "node": "run/start@1", "inputs": {
                "workflow": "workflows/hold@1", "key": "acct-1", "wait": false,
                "onBusy": on_busy } }
        ] }))
        .unwrap()
    };
    let engine = EngineBuilder::new()
        .workflow("workflows/start@1", start("queue"))
        .workflow("workflows/start-or-skip@1", start("skip"))
        .workflow(
            "workflows/hold@1",
            serde_json::from_value(json!({ "name": "Hold", "result": "${go}", "steps": [
                { "name": "go", "wait": { "event": "go" } }
            ] }))
            .unwrap(),
        )
        .clock(Arc::clone(&clock) as Arc<dyn Clock>)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .build()
        .unwrap()
        .0;
    let started = |wf: &'static str, run: &'static str| {
        engine.call_with_options(wf, json!({}), run_opts(run))
    };
    let first = started("workflows/start@1", "run_q1").await.unwrap();
    assert_eq!(
        first,
        json!({ "runId": "run_q1:child", "status": "running" })
    );
    let second = started("workflows/start@1", "run_q2").await.unwrap();
    assert_eq!(
        second,
        json!({ "runId": "run_q2:child", "status": "queued" })
    );
    let skipped = started("workflows/start-or-skip@1", "run_q3")
        .await
        .unwrap();
    assert_eq!(skipped["status"], json!("skipped"));
    assert!(store.get_run("run_q3:child").await.unwrap().is_none());

    let status = |id: &'static str| {
        let store = Arc::clone(&store);
        async move { store.get_run(id).await.unwrap().unwrap().status }
    };
    engine.process_claimed(10).await.unwrap();
    assert_eq!(status("run_q1:child").await, RunStatus::Waiting);
    assert_eq!(
        status("run_q2:child").await,
        RunStatus::Queued,
        "the key is still held"
    );
    let go = SignalTarget::Run("run_q1:child".to_owned());
    engine.signal(&go, "go", &json!(1), None).await.unwrap();
    engine.process_claimed(10).await.unwrap();
    assert_eq!(status("run_q1:child").await, RunStatus::Completed);
    engine.process_claimed(10).await.unwrap();
    assert_eq!(
        status("run_q2:child").await,
        RunStatus::Waiting,
        "its turn came"
    );
}

/// CLOUD-34: a step still running past its `deadline` alerts once (`deadline_missed`), and its
/// late end records `deadline_resolved`; a finished step's deadline never alerts.
async fn assert_a_late_step_alerts_once_and_resolves<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let (calls, open) = (
        Arc::new(AtomicU32::new(0)),
        Arc::new(AtomicBool::new(false)),
    );
    let clock = Arc::new(FixedClock::new(99_600));
    let store = Arc::new(open_store().await);
    let engine = Arc::new(
        EngineBuilder::new()
            .node(gate("late/slow@1", &calls, &open, 0))
            .workflow(
                "workflows/late@1",
                serde_json::from_value(json!({ "name": "Late", "result": "${slow}", "steps": [
                    { "name": "slow", "node": "late/slow@1", "deadline": "1s" }
                ] }))
                .unwrap(),
            )
            .clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .build()
            .unwrap()
            .0,
    );
    let running = Arc::clone(&engine);
    let call = tokio::spawn(async move {
        running
            .call_with_options("workflows/late@1", json!({}), run_opts("run_late"))
            .await
    });
    wait_until(|| calls.load(Ordering::SeqCst) == 1).await;
    assert_eq!(engine.alert_deadlines(10).await.unwrap(), 0, "not due yet");
    clock.advance_ms(1_500);
    assert_eq!(engine.alert_deadlines(10).await.unwrap(), 1);
    assert_eq!(
        engine.alert_deadlines(10).await.unwrap(),
        0,
        "it alerts once"
    );
    open.store(true, Ordering::SeqCst);
    call.await.unwrap().unwrap();
    let kinds: Vec<RunEventKind> = store
        .list_events("run_late")
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.step_key == "slow")
        .map(|e| e.kind)
        .collect();
    assert!(kinds.contains(&RunEventKind::DeadlineMissed), "{kinds:?}");
    assert!(kinds.contains(&RunEventKind::DeadlineResolved), "{kinds:?}");

    // On time: the step's end clears its deadline before it is due.
    let on_time = engine.call_with_options("workflows/late@1", json!({}), run_opts("run_late_2"));
    on_time.await.unwrap();
    clock.advance_ms(5_000);
    assert_eq!(engine.alert_deadlines(10).await.unwrap(), 0);
}

/// A node with an effect that counts its calls, fails with `fail` when set, and on its first
/// call waits until `open` (a step a test can crash in).
struct UnwindNode {
    contract: NodeContract,
    calls: Arc<AtomicU32>,
    fail: Option<&'static str>,
    open: Option<Arc<AtomicBool>>,
}

#[async_trait]
impl NodeHandler for UnwindNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let count = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(open) = &self.open
            && count == 1
        {
            wait_until(|| open.load(Ordering::SeqCst)).await;
        }
        if let Some(code) = self.fail {
            return Err(ctx.fail(code, "refused"));
        }
        Ok(json!({ "ok": true, "call": count }))
    }
}

/// Three steps with undos, then `boom@1`, which declines; `undo-b@1` fails with `undo_b_fail`.
fn unwind_engine<S: RunJournal + 'static>(
    store: &Arc<S>,
    clock: &Arc<FixedClock>,
    calls: &BTreeMap<&'static str, Arc<AtomicU32>>,
    undo_b: (Option<&'static str>, Option<Arc<AtomicBool>>),
) -> blok_engine::Engine {
    let node = |id: &'static str, fail, open| {
        Arc::new(UnwindNode {
            contract: effect_contract(&format!("unwind/{id}@1"), vec!["declined", "undo_b_fail"]),
            calls: Arc::clone(&calls[id]),
            fail,
            open,
        })
    };
    let step = |name: &str| {
        json!({ "name": name, "node": format!("unwind/{name}@1"),
            "undo": [{ "name": format!("undo-{name}"), "node": format!("unwind/undo-{name}@1") }] })
    };
    let mut builder = EngineBuilder::new();
    for id in ["a", "b", "c", "undo-a", "undo-c"] {
        builder = builder.node(node(id, None, None));
    }
    builder
        .node(node("boom", Some("declined"), None))
        .node(node("undo-b", undo_b.0, undo_b.1))
        .workflow(
            "workflows/unwind@1",
            serde_json::from_value(json!({ "name": "Unwind", "steps": [
                step("a"), step("b"), step("c"), { "name": "boom", "node": "unwind/boom@1" }
            ] }))
            .unwrap(),
        )
        .clock(Arc::clone(clock) as Arc<dyn Clock>)
        .journal(Arc::clone(store) as Arc<dyn RunJournal>)
        .build()
        .unwrap()
        .0
}

fn unwind_calls() -> BTreeMap<&'static str, Arc<AtomicU32>> {
    ["a", "b", "c", "boom", "undo-a", "undo-b", "undo-c"]
        .into_iter()
        .map(|id| (id, Arc::new(AtomicU32::new(0))))
        .collect()
}

/// CLOUD-35: the process dies during the second of three undos; once its lease is gone a resume
/// finishes the unwinding (the done undo is not run again) and never runs the failed step again.
async fn assert_a_crash_mid_unwind_resumes_the_undos<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let (calls, open) = (unwind_calls(), Arc::new(AtomicBool::new(false)));
    let clock = Arc::new(FixedClock::new(99_700));
    let store = Arc::new(open_store().await);
    let first = Arc::new(unwind_engine(
        &store,
        &clock,
        &calls,
        (None, Some(Arc::clone(&open))),
    ));
    let running = Arc::clone(&first);
    let call = tokio::spawn(async move {
        running
            .call_with_options("workflows/unwind@1", json!({}), run_opts("run_unwind"))
            .await
    });
    let undo_b = Arc::clone(&calls["undo-b"]);
    wait_until(|| undo_b.load(Ordering::SeqCst) == 1).await;
    call.abort();
    drop(first);
    let run = store.get_run("run_unwind").await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Unwinding);
    assert!(run.error.unwrap_or_default().contains("declined"));

    open.store(true, Ordering::SeqCst);
    clock.advance_ms(RUN_LEASE_MS + 1);
    let second = unwind_engine(&store, &clock, &calls, (None, None));
    let err = second.resume_run("run_unwind").await.unwrap_err();
    assert_eq!(err.code, "declined", "{err:?}");
    let run = store.get_run("run_unwind").await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Compensated);
    let count = |id: &str| calls[id].load(Ordering::SeqCst);
    assert_eq!(count("boom"), 1, "the failed step never runs again");
    assert_eq!(
        (count("undo-c"), count("undo-b"), count("undo-a")),
        (1, 2, 1)
    );
}

/// CLOUD-35: an undo that fails leaves the run `stuck`, naming it; a person abandons it with a
/// reason, which only a stuck or failed run takes.
async fn assert_a_failed_undo_leaves_the_run_stuck_until_abandoned<F, Fut, S>(open_store: &F)
where
    F: Fn() -> Fut,
    Fut: Future<Output = S>,
    S: RunJournal + 'static,
{
    let calls = unwind_calls();
    let clock = Arc::new(FixedClock::new(99_800));
    let store = Arc::new(open_store().await);
    let engine = unwind_engine(&store, &clock, &calls, (Some("undo_b_fail"), None));
    let call = engine.call_with_options("workflows/unwind@1", json!({}), run_opts("run_stuck"));
    assert_eq!(call.await.unwrap_err().code, "declined");
    let run = store.get_run("run_stuck").await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Stuck);
    let error = run.error.unwrap_or_default();
    assert!(error.contains("undo of \"b\" failed"), "{error}");
    assert_eq!(
        calls["undo-a"].load(Ordering::SeqCst),
        1,
        "the other undos still ran"
    );
    let kinds: Vec<RunEventKind> = store
        .list_events("run_stuck")
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.kind)
        .collect();
    assert!(kinds.contains(&RunEventKind::UndoFailed), "{kinds:?}");

    engine
        .abandon_run("run_stuck", "refunded by hand", Some("ops@acme".to_owned()))
        .await
        .unwrap();
    let run = store.get_run("run_stuck").await.unwrap().unwrap();
    assert_eq!(run.status, RunStatus::Abandoned);
    let abandoned = run.abandoned.unwrap();
    assert_eq!(abandoned.reason, "refunded by hand");
    assert_eq!(abandoned.by.as_deref(), Some("ops@acme"));
    assert_eq!(abandoned.at_ms, 99_800);
    let again = engine
        .abandon_run("run_stuck", "twice", None)
        .await
        .unwrap_err();
    assert_eq!(again.code, "run_not_abandonable");
}
