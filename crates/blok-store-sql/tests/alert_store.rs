//! `AlertStore` on SQLite (CLOUD-16): alerts saved, replaced and deleted in one transaction,
//! silences put, expired and cleaned up; migration 14 recorded.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use blok_alerting::{
    Alert, AlertManager, AlertState, AlertStore, MatchOp, Matcher, QueryEngine, RunStarter, Sample,
    Silence, WorkflowNotifier, load_rules,
};
use blok_domain::BlokError;
use blok_engine::{SqlGateway, SqlStatement};
use blok_store_sql::SqlStore;

fn alert(rule: &str, fp: &str, state: AlertState) -> Alert {
    Alert {
        rule: rule.to_owned(),
        fingerprint: fp.to_owned(),
        labels: [("alertname".to_owned(), "X".to_owned())].into(),
        annotations: blok_alerting::Labels::default(),
        state,
        value: Some(f64::NAN).filter(|v| v.is_finite()),
        active_at: 1,
        fired_at: Some(2),
        resolved_at: None,
        last_seen_at: 3,
        keep_firing_since: None,
        last_sent_at: Some(2),
        notified: true,
        resolved_sent: false,
    }
}

#[tokio::test]
async fn alerts_and_silences_round_trip() {
    let store = SqlStore::in_memory_sqlite().await.unwrap();
    round_trip(&store).await;
}

/// The same on the configured Postgres, in a schema of its own.
#[tokio::test]
async fn alerts_and_silences_round_trip_on_postgres() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let admin = SqlStore::connect(&dsn).await.unwrap();
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let schema = format!("blok_alerts_{nanos}");
    let sql = |sql: String| SqlStatement {
        sql,
        params: Vec::new(),
        expect: None,
    };
    admin
        .run(&[sql(format!("CREATE SCHEMA {schema}"))])
        .await
        .unwrap();
    let sep = if dsn.contains('?') { '&' } else { '?' };
    let store = SqlStore::connect(&format!("{dsn}{sep}options=-c%20search_path%3D{schema}"))
        .await
        .unwrap();
    round_trip(&store).await;
    store.close().await;
    admin
        .run(&[sql(format!("DROP SCHEMA {schema} CASCADE"))])
        .await
        .unwrap();
}

async fn round_trip(store: &SqlStore) {
    let out = store
        .run(&[SqlStatement {
            sql: "SELECT name FROM blok_schema_migrations WHERE version = 17".to_owned(),
            params: Vec::new(),
            expect: None,
        }])
        .await
        .unwrap();
    assert_eq!(out[0].rows[0]["name"], "alerting");

    let a = alert("g/X", "aa", AlertState::Pending);
    let b = alert("g/X", "bb", AlertState::Firing);
    store
        .save_alerts(&[a.clone(), b.clone()], &[])
        .await
        .unwrap();
    let mut a2 = a.clone();
    a2.state = AlertState::Firing;
    store
        .save_alerts(&[a2.clone()], &[("g/X".to_owned(), "bb".to_owned())])
        .await
        .unwrap();
    assert_eq!(store.load_alerts().await.unwrap(), [a2]);

    let silence = Silence {
        id: "s1".to_owned(),
        matchers: vec![Matcher::new("alertname", MatchOp::Regex, "X|Y")],
        starts_at: 100,
        ends_at: 1_000,
        created_by: "ana".to_owned(),
        comment: "deploy".to_owned(),
        updated_at: 50,
    };
    store.put_silence(&silence).await.unwrap();
    assert_eq!(
        store.list_silences().await.unwrap(),
        std::slice::from_ref(&silence)
    );
    assert!(store.expire_silence("s1", 10).await.unwrap());
    assert!(!store.expire_silence("nope", 10).await.unwrap());
    let expired = &store.list_silences().await.unwrap()[0];
    assert_eq!((expired.starts_at, expired.ends_at), (10, 10));
    assert_eq!(store.delete_expired_silences(5).await.unwrap(), 0);
    assert_eq!(store.delete_expired_silences(11).await.unwrap(), 1);
}

struct Up;

impl QueryEngine for Up {
    fn instant(&self, _expr: &str, _at_ms: i64) -> Result<Vec<Sample>, BlokError> {
        Ok(vec![Sample {
            labels: blok_alerting::Labels::default(),
            value: 0.0,
        }])
    }
}

struct Nowhere;

#[async_trait::async_trait]
impl RunStarter for Nowhere {
    async fn start_run(&self, _: &str, _: &str, _: serde_json::Value) -> Result<(), BlokError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_manager_keeps_its_alerts_in_the_database() {
    let store = SqlStore::in_memory_sqlite().await.unwrap();
    let rules = r#"{ "groups": [{ "name": "g", "rules": [{ "alert": "Down", "expr": "up == 0", "for": "1m",
        "notify": [{ "via": "mail", "to": "a@b.c" }] }] }] }"#;
    let notifier = WorkflowNotifier::new(Nowhere);
    let mut manager = AlertManager::start(load_rules(rules).unwrap(), &store)
        .await
        .unwrap();
    manager.tick(0, &Up, &store, &notifier).await.unwrap();
    let mut manager = AlertManager::start(load_rules(rules).unwrap(), &store)
        .await
        .unwrap();
    let report = manager.tick(60_000, &Up, &store, &notifier).await.unwrap();
    assert_eq!(report.sent, 1);
    let stored = store.load_alerts().await.unwrap();
    assert_eq!(stored[0].state, AlertState::Firing);
    assert_eq!(stored[0].active_at, 0);
}
