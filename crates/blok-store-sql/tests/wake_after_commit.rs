//! BLOK-298: this process announces the work it queues after its commit, so commits that queue
//! work do not wait for each other's disk write; anyone else's is announced by the triggers.
//! Postgres only (`BLOK_TEST_POSTGRES_URL`, a server's maintenance database).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use blok_engine::{SqlGateway, SqlStatement};
use blok_store_sql::{ScratchDatabase, SqlStore, wake_listen};
use tokio::sync::mpsc::Receiver;

fn insert(id: &str) -> SqlStatement {
    SqlStatement {
        sql: format!(
            "INSERT INTO blok_dispatch (id, queue, payload_json, status, attempts, created_at_ms)
             VALUES ('{id}', 'mail', '{{}}', 'pending', 0, 1)"
        ),
        params: Vec::new(),
        expect: None,
    }
}

async fn heard(inbox: &mut Receiver<String>) -> Option<String> {
    tokio::time::timeout(Duration::from_millis(700), inbox.recv())
        .await
        .ok()
        .flatten()
}

#[tokio::test]
async fn work_is_announced_once_committed_whoever_queues_it() {
    let Ok(server) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: BLOK_TEST_POSTGRES_URL is not set");
        return;
    };
    let scratch = ScratchDatabase::create(&server, "blok_wake_after_commit")
        .await
        .unwrap();
    let store = SqlStore::connect(scratch.url()).await.unwrap();
    let mut inbox = wake_listen(scratch.url()).await.unwrap();

    store.run(&[insert("alone")]).await.unwrap();
    assert_eq!(heard(&mut inbox).await.as_deref(), Some("queue"));

    let tx = store.begin().await.unwrap();
    tx.run(&[insert("block")], false).await.unwrap();
    assert_eq!(heard(&mut inbox).await, None, "announced before its commit");
    tx.commit(None).await.unwrap();
    assert_eq!(heard(&mut inbox).await.as_deref(), Some("queue"));

    // A job whose queue is known is announced for that queue alone (BLOK-392).
    let mut named = insert("named");
    named.sql = named.sql.replace("'named', 'mail'", "$1, $2");
    named.params = vec![serde_json::json!("named"), serde_json::json!("post")];
    let tx = store.begin().await.unwrap();
    let mut here = blok_engine::wakeups().queue("post");
    let other = blok_engine::wakeups().queue("mail");
    tx.run(&[named], false).await.unwrap();
    assert!(!here.has_changed().unwrap(), "woken before its commit");
    tx.commit(None).await.unwrap();
    assert!(here.has_changed().unwrap() && !other.has_changed().unwrap());
    let topic = blok_engine::wakeups().queue_topic("post");
    assert_eq!(heard(&mut inbox).await, Some(topic.clone()));
    here.mark_unchanged();
    blok_engine::wakeups().wake(&topic);
    assert!(
        !here.has_changed().unwrap(),
        "its own announcement wakes nobody twice"
    );

    let tx = store.begin().await.unwrap();
    tx.run(&[insert("undone")], false).await.unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(
        heard(&mut inbox).await,
        None,
        "announced though rolled back"
    );

    // Another program on the same database, which does not announce for itself.
    let other = SqlStore::connect_external(scratch.url(), 1).await.unwrap();
    other.run(&[insert("outside")]).await.unwrap();
    assert_eq!(heard(&mut inbox).await.as_deref(), Some("queue"));

    other.close().await;
    store.close().await;
    drop(inbox);
    let _ = scratch.drop_database().await;
}
