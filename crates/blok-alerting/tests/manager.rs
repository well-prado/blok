#![allow(unknown_lints, clippy::assert_is_empty)]
//! One pass with its I/O: silences read from the store, notifications delivered by starting the
//! app's notify workflow, alerts written back and restored after a restart.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use std::sync::Mutex;

use async_trait::async_trait;
use blok_alerting::{
    AlertManager, AlertStore, MatchOp, Matcher, MemoryAlertStore, RunStarter, Silence,
    WorkflowNotifier, load_rules, put_silence,
};
use blok_domain::BlokError;
use common::{FakeEngine, M, sample};
use serde_json::Value;

#[derive(Debug, Default)]
struct Starter {
    runs: Mutex<Vec<(String, String, Value)>>,
    fail: Mutex<bool>,
}

#[async_trait]
impl RunStarter for &Starter {
    async fn start_run(&self, workflow: &str, run_id: &str, body: Value) -> Result<(), BlokError> {
        if *self.fail.lock().unwrap() {
            return Err(BlokError::invalid_input("journal down", "test"));
        }
        self.runs
            .lock()
            .unwrap()
            .push((workflow.to_owned(), run_id.to_owned(), body));
        Ok(())
    }
}

const RULES: &str = r#"{ "defaults": { "interval": "30s" }, "groups": [{ "name": "durable", "rules": [
  { "alert": "BlokJournalDown", "expr": "blok_journal_up == 0", "for": "1m", "severity": "critical",
    "annotations": { "summary": "The durable journal does not answer" },
    "notify": [{ "via": "mail", "to": "oncall@example.com" },
               { "via": "notifications", "to": "usr_admin", "channels": ["in_app", "email"] },
               { "via": "webhooks", "url": "https://hooks.example.com/blok" }] } ] }] }"#;

#[tokio::test]
async fn delivers_through_the_notify_workflow_and_survives_a_restart() {
    let store = MemoryAlertStore::default();
    let engine = FakeEngine::default();
    let starter = Starter::default();
    let notifier = WorkflowNotifier::new(&starter);
    engine.set(
        "blok_journal_up == 0",
        vec![sample(&[("instance", "a")], 0.0)],
    );

    let mut manager = AlertManager::start(load_rules(RULES).unwrap(), &store)
        .await
        .unwrap();
    let report = manager.tick(0, &engine, &store, &notifier).await.unwrap();
    assert_eq!((report.evaluated_rules, report.sent), (1, 0));
    assert_eq!(
        store.load_alerts().await.unwrap().len(),
        1,
        "the pending alert is stored"
    );
    assert_eq!(manager.next_tick_in(10_000), Some(20_000));

    // A restart: the stored alert carries its `for` on.
    let mut manager = AlertManager::start(load_rules(RULES).unwrap(), &store)
        .await
        .unwrap();
    let report = manager.tick(M, &engine, &store, &notifier).await.unwrap();
    assert_eq!(report.sent, 3);
    let runs = starter.runs.lock().unwrap().clone();
    assert!(
        runs.iter()
            .all(|(wf, id, _)| wf == "workflows/alerts/notify@1" && id.starts_with("alert:"))
    );
    let vias: Vec<&str> = runs
        .iter()
        .map(|(_, _, b)| b["via"].as_str().unwrap())
        .collect();
    assert_eq!(vias, ["mail", "notifications", "webhooks"]);
    let mail = &runs[0].2;
    assert_eq!(mail["to"], "oncall@example.com");
    assert_eq!(mail["status"], "firing");
    assert_eq!(mail["severity"], "critical");
    assert_eq!(
        mail["subject"],
        "[FIRING] BlokJournalDown: The durable journal does not answer"
    );
    assert_eq!(runs[1].2["channels"][1], "email");
    assert_eq!(runs[2].2["url"], "https://hooks.example.com/blok");
    let ids: std::collections::BTreeSet<&String> = runs.iter().map(|(_, id, _)| id).collect();
    assert_eq!(ids.len(), 3, "one run per target");
}

#[tokio::test]
async fn a_failed_delivery_is_retried_and_a_silence_mutes_it() {
    let store = MemoryAlertStore::default();
    let engine = FakeEngine::default();
    let starter = Starter::default();
    let notifier = WorkflowNotifier::new(&starter);
    engine.set("blok_journal_up == 0", vec![sample(&[], 0.0)]);
    let mut manager = AlertManager::start(load_rules(RULES).unwrap(), &store)
        .await
        .unwrap();
    manager.tick(0, &engine, &store, &notifier).await.unwrap();

    *starter.fail.lock().unwrap() = true;
    let report = manager.tick(M, &engine, &store, &notifier).await.unwrap();
    assert_eq!(report.failed.len(), 3);
    let stored = store.load_alerts().await.unwrap();
    assert_eq!(
        stored[0].last_sent_at, None,
        "the store says it was not sent"
    );

    *starter.fail.lock().unwrap() = false;
    let report = manager
        .tick(M + 30_000, &engine, &store, &notifier)
        .await
        .unwrap();
    assert_eq!(report.sent, 3);

    // Resolved while silenced: muted, as Alertmanager does.
    let silence = Silence {
        id: "sil_maint".to_owned(),
        matchers: vec![Matcher::new("alertname", MatchOp::Equal, "BlokJournalDown")],
        starts_at: 0,
        ends_at: 10 * M,
        created_by: "ana".to_owned(),
        comment: "maintenance".to_owned(),
        updated_at: 0,
    };
    put_silence(&store, &silence).await.unwrap();
    engine.set("blok_journal_up == 0", vec![]);
    let report = manager
        .tick(2 * M, &engine, &store, &notifier)
        .await
        .unwrap();
    assert_eq!(report.sent, 0);
    let bad = Silence {
        matchers: vec![],
        ..silence
    };
    assert!(put_silence(&store, &bad).await.is_err());
}

#[tokio::test]
async fn silences_expire_and_old_ones_are_deleted() {
    let store = MemoryAlertStore::default();
    let silence = Silence {
        id: "s".to_owned(),
        matchers: vec![Matcher::new("alertname", MatchOp::Equal, "X")],
        starts_at: 5 * M,
        ends_at: 60 * M,
        created_by: "ana".to_owned(),
        comment: String::new(),
        updated_at: 0,
    };
    store.put_silence(&silence).await.unwrap();
    assert!(store.expire_silence("s", M).await.unwrap());
    assert!(!store.expire_silence("nope", M).await.unwrap());
    let s = &store.list_silences().await.unwrap()[0];
    assert_eq!(
        (s.starts_at, s.ends_at),
        (M, M),
        "a pending silence never starts"
    );
    let engine = FakeEngine::default();
    let starter = Starter::default();
    let notifier = WorkflowNotifier::new(&starter);
    let mut manager = AlertManager::start(load_rules(RULES).unwrap(), &store)
        .await
        .unwrap();
    manager
        .tick(
            M + blok_alerting::SILENCE_RETENTION_MS + 1,
            &engine,
            &store,
            &notifier,
        )
        .await
        .unwrap();
    assert!(store.list_silences().await.unwrap().is_empty());
}
