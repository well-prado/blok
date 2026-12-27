//! What the project was at each release (BLOK-449): a release is written when the project is not
//! the last one written, holds only what changed, and gives back what any of them had. Replicas
//! that start together write one. On SQLite, and on Postgres when `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use blok_engine::SqlGateway;
use blok_engine::releases::{Part, PartKind, ReleaseAbout, Releases};
use blok_store_sql::{ScratchDatabase, SqlStore};
use futures::future::join_all;
use serde_json::{Value, json};

fn workflow(id: &str, text: &str) -> Part {
    Part {
        kind: PartKind::Workflow,
        id: id.to_owned(),
        about: json!({ "file": format!("{id}.json"), "language": "json" }),
        body: Some(json!({ "text": text })),
    }
}

fn file(path: &str, hash: &str) -> Part {
    Part {
        kind: PartKind::File,
        id: path.to_owned(),
        about: json!({ "hash": hash }),
        body: None,
    }
}

fn by(who: &str) -> ReleaseAbout {
    ReleaseAbout {
        by: Some(who.to_owned()),
        blok: Some("3.0.0".to_owned()),
        ..ReleaseAbout::default()
    }
}

async fn text(releases: &Releases, id: &str, number: i64) -> Value {
    let read = releases.read(PartKind::Workflow, id, number).await;
    read.unwrap()
        .map_or(Value::Null, |part| part["text"].clone())
}

async fn keeps_each_release(store: &Arc<SqlStore>) {
    let releases = Releases::new(Arc::clone(store) as Arc<dyn SqlGateway>);
    let first = [workflow("a", "a1"), workflow("b", "b1"), file("q.sql", "1")];
    // Several replicas start together.
    let ana = by("Ana");
    let started = join_all((0..4).map(|_| releases.record(&ana, &first, 1_000))).await;
    let wrote: Vec<_> = started.into_iter().filter_map(Result::unwrap).collect();
    assert_eq!(wrote, [1]);

    // The same project published by somebody else is no other release; another BLOK is.
    assert_eq!(releases.record(&by("Rui"), &first, 2).await.unwrap(), None);
    let second = [workflow("a", "a2"), file("q.sql", "1"), workflow("c", "c1")];
    let rui = by("Rui");
    assert_eq!(
        releases.record(&rui, &second, 2_000).await.unwrap(),
        Some(2)
    );
    // Back to the first: a release of its own, that keeps no text again.
    assert_eq!(releases.record(&ana, &first, 3_000).await.unwrap(), Some(3));
    let mut newer = by("Ana");
    newer.blok = Some("3.0.1".to_owned());
    assert_eq!(
        releases.record(&newer, &first, 4_000).await.unwrap(),
        Some(4)
    );

    lists_them(&releases).await;
    reads_each(&releases).await;
}

async fn lists_them(releases: &Releases) {
    let listed = releases.list(i64::MAX, 3).await.unwrap();
    let said = serde_json::to_value(&listed).unwrap();
    assert_eq!(said[2]["number"], 2, "{said:#}");
    assert_eq!(
        (&said[2]["by"], &said[2]["atMs"]),
        (&json!("Rui"), &json!(2_000))
    );
    assert_eq!(
        said[2]["changes"],
        json!({ "workflow": { "added": 1, "changed": 1, "removed": 1 } })
    );
    assert_eq!(said[0]["changes"], json!({}));
    let older = releases.list(2, 10).await.unwrap();
    assert_eq!(older.len(), 1);
    assert_eq!(older[0].changes[&PartKind::File]["added"], 1);
}

async fn reads_each(releases: &Releases) {
    let history = releases.history(PartKind::Workflow, "b", 10).await.unwrap();
    let said: Vec<_> = history
        .iter()
        .map(|c| (c.number, c.change.as_str()))
        .collect();
    assert_eq!(said, [(3, "added"), (2, "removed"), (1, "added")]);

    assert_eq!(text(releases, "a", 1).await, "a1");
    assert_eq!(text(releases, "a", 2).await, "a2");
    assert_eq!(text(releases, "a", 4).await, "a1");
    assert_eq!(text(releases, "b", 2).await, Value::Null);
    let state = releases.state(2).await.unwrap();
    let had: Vec<_> = state
        .iter()
        .map(|kept| (kept.id.as_str(), kept.since))
        .collect();
    assert_eq!(had, [("q.sql", 1), ("a", 2), ("c", 2)]);
}

#[tokio::test]
async fn a_release_keeps_what_changed_on_sqlite() {
    let store = Arc::new(SqlStore::connect("sqlite::memory:").await.unwrap());
    store.migrate().await.unwrap();
    keeps_each_release(&store).await;
}

#[tokio::test]
async fn a_release_keeps_what_changed_on_postgres() {
    let Ok(admin) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        eprintln!("skipped: set BLOK_TEST_POSTGRES_URL");
        return;
    };
    let name = format!("blok_releases_{}", std::process::id());
    let scratch = ScratchDatabase::create(&admin, &name).await.unwrap();
    let store = Arc::new(SqlStore::connect(scratch.url()).await.unwrap());
    store.migrate().await.unwrap();
    keeps_each_release(&store).await;
    scratch.drop_database().await.unwrap();
}
