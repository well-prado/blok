//! A process that hears of every pause (BLOK-673) holds no request back to ask the database again,
//! and knows of a pause made elsewhere at its next request.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use blok_domain::{BlokError, Workflow};
use blok_engine::{Engine, EngineBuilder, MetadataRecord, PAUSES, StudioMetadataStore};
use blok_store_memory::MemoryStore;
use serde_json::json;

const HELLO: &str = "workflows/hello@1";
/// How long the database takes to answer.
const FAR: Duration = Duration::from_millis(200);
/// Past the 2 s for which what was read needs no other look.
const LATER: Duration = Duration::from_millis(2_100);

/// A database far away, whose changes are heard of while `hears` is not 0.
#[derive(Default)]
struct Far {
    kept: MemoryStore,
    hears: AtomicU64,
    reads: AtomicU64,
}

#[async_trait]
impl StudioMetadataStore for Far {
    async fn put(&self, record: &MetadataRecord) -> Result<(), BlokError> {
        self.kept.put(record).await
    }
    async fn get(&self, namespace: &str, key: &str) -> Result<Option<MetadataRecord>, BlokError> {
        self.kept.get(namespace, key).await
    }
    async fn list(&self, namespace: &str) -> Result<Vec<MetadataRecord>, BlokError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        tokio::time::sleep(FAR).await;
        self.kept.list(namespace).await
    }
    async fn delete(&self, namespace: &str, key: &str) -> Result<bool, BlokError> {
        self.kept.delete(namespace, key).await
    }
    fn pauses_heard(&self) -> Option<u64> {
        Some(self.hears.load(Ordering::SeqCst)).filter(|heard| *heard > 0)
    }
}

impl Far {
    /// A pause of [`HELLO`] made by another replica.
    async fn paused_elsewhere(&self) {
        let record = MetadataRecord {
            namespace: PAUSES.to_owned(),
            key: HELLO.to_owned(),
            value: json!({}),
            updated_at_ms: 1,
        };
        self.kept.put(&record).await.unwrap();
    }
}

fn engine(store: &Arc<Far>) -> Engine {
    let hello: Workflow = serde_json::from_value(json!({
        "name": "hello",
        "trigger": { "http": { "method": "GET", "path": "/hello", "errors": { "random_unavailable": 500 } } },
        "steps": [{ "name": "id", "node": "id/uuid@1" }]
    }))
    .unwrap();
    let (engine, _) = EngineBuilder::new()
        .pauses(Arc::clone(store) as Arc<dyn StudioMetadataStore>)
        .workflow(HELLO, hello)
        .build()
        .unwrap();
    engine
}

/// Whether it is paused, and whether the answer waited for the database.
async fn asks(engine: &Engine) -> (bool, bool) {
    let began = Instant::now();
    let paused = engine.is_paused(HELLO).await;
    (paused, began.elapsed() >= FAR)
}

#[tokio::test]
async fn a_request_waits_for_no_look_while_changes_are_heard_of() {
    let store = Arc::new(Far::default());
    store.hears.store(1, Ordering::SeqCst);
    let engine = engine(&store);
    assert_eq!(asks(&engine).await, (false, true), "nothing was read yet");

    tokio::time::sleep(LATER).await;
    assert_eq!(asks(&engine).await, (false, false));
    tokio::time::sleep(FAR * 2).await;
    let reads = store.reads.load(Ordering::SeqCst);
    assert_eq!(reads, 2, "it looked again behind the request");

    store.paused_elsewhere().await;
    store.hears.store(2, Ordering::SeqCst);
    assert_eq!(asks(&engine).await, (true, true), "heard of at once");
}

#[tokio::test]
async fn a_notice_that_never_came_is_made_up_for_behind_the_next_request() {
    let store = Arc::new(Far::default());
    store.hears.store(1, Ordering::SeqCst);
    let engine = engine(&store);
    asks(&engine).await;
    store.paused_elsewhere().await;
    tokio::time::sleep(LATER).await;
    assert_eq!(asks(&engine).await, (false, false));
    tokio::time::sleep(FAR * 2).await;
    assert_eq!(asks(&engine).await, (true, false));
}

#[tokio::test]
async fn a_process_that_hears_nothing_asks_before_it_answers() {
    let store = Arc::new(Far::default());
    let engine = engine(&store);
    asks(&engine).await;
    store.paused_elsewhere().await;
    tokio::time::sleep(LATER).await;
    assert_eq!(asks(&engine).await, (true, true));
}
