//! Verifies `MemoryStore` against the shared 6-trait LSP Conformance & Crash-Replay Chaos Suite.
use blok_store_memory::MemoryStore;
use blok_store_memory::conformance::{
    assert_all_store_traits_conformance, assert_durable_crash_replay_wait_and_undo,
    assert_failed_runs_start_the_workflows_that_hear, assert_run_search_conformance,
    assert_runs_can_be_cancelled, assert_runs_have_a_timeout,
};

#[tokio::test]
async fn memory_store_passes_all_six_isp_traits_conformance() {
    let store = MemoryStore::new();
    assert_all_store_traits_conformance(&store).await;
}

#[tokio::test]
async fn memory_store_passes_durable_crash_replay_wait_and_lifo_undo() {
    let shared = MemoryStore::new();
    Box::pin(assert_durable_crash_replay_wait_and_undo(|| {
        let cloned = shared.clone();
        async move { cloned }
    }))
    .await;
}

#[tokio::test]
async fn memory_store_stops_a_run_when_asked() {
    assert_runs_can_be_cancelled(|| async { MemoryStore::new() }).await;
    assert_runs_have_a_timeout(|| async { MemoryStore::new() }).await;
}

#[tokio::test]
async fn memory_store_finds_runs() {
    assert_run_search_conformance(&MemoryStore::new()).await;
}

#[tokio::test]
async fn memory_store_tells_of_failed_runs() {
    assert_failed_runs_start_the_workflows_that_hear(|| async { MemoryStore::new() }).await;
}
