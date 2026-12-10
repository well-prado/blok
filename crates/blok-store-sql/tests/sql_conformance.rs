//! Verifies unified `SqlStore` against the shared 6-trait LSP Conformance & Disk Crash-Replay Suite.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use blok_store_memory::conformance::{
    assert_all_store_traits_conformance, assert_durable_crash_replay_wait_and_undo,
};
use blok_store_sql::SqlStore;

#[tokio::test]
async fn sqlite_in_memory_passes_all_six_isp_traits_conformance() {
    let store = SqlStore::in_memory_sqlite().await.unwrap();
    assert_all_store_traits_conformance(&store).await;
    store.close().await;
}

#[tokio::test]
async fn sqlite_disk_backed_passes_sigkill_crash_replay_durable_wait_and_lifo_undo() {
    let db_path =
        std::env::temp_dir().join(format!("blok-sql-chaos-{}.sqlite", std::process::id()));
    let _ = std::fs::remove_file(&db_path);
    let url = format!("sqlite://{}?mode=rwc", db_path.display());

    // Every simulated crash completely drops the previous Engine + SqlStore connection pool
    // and opens a brand-new SqlStore against the same SQLite file on disk!
    assert_durable_crash_replay_wait_and_undo(|| {
        let dsn = url.clone();
        async move { SqlStore::connect(&dsn).await.unwrap() }
    })
    .await;

    let _ = std::fs::remove_file(&db_path);
}

#[tokio::test]
async fn postgres_passes_conformance_and_crash_replay_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let store = SqlStore::connect(&dsn).await.unwrap();
    assert_all_store_traits_conformance(&store).await;
    store.close().await;

    assert_durable_crash_replay_wait_and_undo(|| {
        let url = dsn.clone();
        async move { SqlStore::connect(&url).await.unwrap() }
    })
    .await;
}
