//! BLOK-694: whoever gives up on a commit, at any moment of it, leaves SQLite's one connection as
//! it should be: the next transaction given up on is undone, and the ones after it run.
#![allow(clippy::unwrap_used)]

use std::time::{Duration, Instant};

use blok_engine::{SqlGateway, SqlStatement};
use blok_store_sql::SqlStore;

fn statement(sql: &str) -> SqlStatement {
    SqlStatement {
        sql: sql.into(),
        params: vec![],
        expect: None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_commit_given_up_on_leaves_the_next_rollback_alone() {
    let dir = std::env::temp_dir().join(format!("blok-abandoned-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let url = format!("sqlite://{}?mode=rwc", dir.join("dev.sqlite").display());
    let store = SqlStore::connect(&url).await.unwrap();
    let table = statement("CREATE TABLE t (v TEXT)");
    store.run(&[table]).await.unwrap();
    for n in 0..2_000 {
        let kept = store.begin().await.unwrap();
        let insert = statement("INSERT INTO t VALUES ('kept')");
        kept.run(&[insert], false).await.unwrap();
        // Asked for, and given up on a little later each time: before, while or after it is done.
        let mut commit = Box::pin(kept.commit(None));
        let _ = futures::poll!(commit.as_mut());
        let end = Instant::now() + Duration::from_nanos((n * 97) % 120_000);
        while Instant::now() < end {
            std::hint::spin_loop();
        }
        drop(commit);
        drop(kept);

        let undone = store.begin().await.unwrap();
        let insert = statement("INSERT INTO t VALUES ('undone')");
        undone.run(&[insert], false).await.unwrap();
        drop(undone);
        let left = statement("SELECT v FROM t WHERE v = 'undone'");
        let left = store.run(&[left]).await.unwrap();
        assert!(left[0].rows.is_empty(), "try {n}");
    }
    drop(store);
    let _ = std::fs::remove_dir_all(&dir);
}
