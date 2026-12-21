//! App migrations (ADR 0029): applied once each in the order given, a failed one rolled back,
//! replicas booting together apply each file once, and an applied file that changed stops it all.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use blok_engine::{SqlGateway, SqlStatement};
use blok_store_sql::{AppMigration, SqlStore};
use serde_json::{Value, json};

fn file(version: i64, name: &str, sql: &str) -> AppMigration {
    AppMigration {
        version,
        name: format!("{version:04}_{name}.sql"),
        sql: sql.to_owned(),
        checksum: format!("sha256:{}", sql.len()),
    }
}

async fn rows(store: &SqlStore, sql: &str) -> Value {
    let st = SqlStatement {
        sql: sql.to_owned(),
        params: Vec::new(),
        expect: None,
    };
    let out = store.run(&[st]).await.unwrap();
    Value::Array(out[0].rows.iter().cloned().map(Value::Object).collect())
}

async fn recorded(store: &SqlStore) -> Vec<i64> {
    store
        .applied_app_migrations()
        .await
        .unwrap()
        .iter()
        .map(|m| m.version)
        .collect()
}

/// Each file logs its turn, and the second one needs the table the first one made.
fn ledger() -> Vec<AppMigration> {
    vec![
        file(
            1,
            "ledger",
            "CREATE TABLE ledger (id BIGINT PRIMARY KEY);
             CREATE TABLE mig_log (turn BIGINT NOT NULL, name TEXT NOT NULL);
             INSERT INTO mig_log VALUES ((SELECT COUNT(*) FROM mig_log), 'ledger');",
        ),
        file(
            2,
            "amount",
            "ALTER TABLE ledger ADD COLUMN amount_minor BIGINT NOT NULL DEFAULT 0;
             INSERT INTO mig_log VALUES ((SELECT COUNT(*) FROM mig_log), 'amount');",
        ),
    ]
}

async fn applies_in_order_once(url: &str) {
    let store = SqlStore::connect(url).await.unwrap();
    let ran = store.apply_app_migrations(&ledger()).await.unwrap();
    assert_eq!(ran, ["0001_ledger.sql", "0002_amount.sql"]);
    assert_eq!(
        rows(&store, "SELECT turn, name FROM mig_log ORDER BY turn").await,
        json!([{ "turn": 0, "name": "ledger" }, { "turn": 1, "name": "amount" }])
    );
    let none: Vec<String> = Vec::new();
    assert_eq!(store.apply_app_migrations(&ledger()).await.unwrap(), none);
    let applied = store.applied_app_migrations().await.unwrap();
    assert_eq!(applied[1].name, "0002_amount.sql");
    assert_eq!(
        applied[1].checksum.as_deref(),
        Some(ledger()[1].checksum.as_str())
    );
    // A version recorded with no file (a newer release migrated first) is left alone.
    assert_eq!(
        store.apply_app_migrations(&ledger()[..1]).await.unwrap(),
        none
    );
    store.close().await;
}

async fn a_failed_file_is_rolled_back_and_stops_the_rest(url: &str) {
    let store = SqlStore::connect(url).await.unwrap();
    let mut files = ledger();
    files.push(file(
        3,
        "broken",
        "CREATE TABLE refunds (id BIGINT PRIMARY KEY);
         INSERT INTO ledger (id) VALUES (1);
         INSERT INTO no_such_table VALUES (1);",
    ));
    files.push(file(4, "after", "CREATE TABLE after_broken (id BIGINT);"));
    let err = store.apply_app_migrations(&files).await.unwrap_err();
    assert_eq!(err.code, "migration_failed", "{}", err.message);
    assert!(err.message.contains("0003_broken.sql"), "{}", err.message);
    assert_eq!(recorded(&store).await, [1, 2]);
    assert_eq!(rows(&store, "SELECT id FROM ledger").await, json!([]));
    for table in ["refunds", "after_broken"] {
        let probe = SqlStatement {
            sql: format!("SELECT 1 FROM {table}"),
            params: Vec::new(),
            expect: None,
        };
        assert!(store.run(&[probe]).await.is_err(), "{table} exists");
    }
    // Fixed (it was never applied, so it may change), it applies with the rest.
    files[2] = file(3, "broken", "CREATE TABLE refunds (id BIGINT PRIMARY KEY);");
    let ran = store.apply_app_migrations(&files).await.unwrap();
    assert_eq!(ran, ["0003_broken.sql", "0004_after.sql"]);
    store.close().await;
}

async fn a_changed_applied_file_stops_before_applying_anything(url: &str) {
    let store = SqlStore::connect(url).await.unwrap();
    store.apply_app_migrations(&ledger()).await.unwrap();
    let mut files = ledger();
    files[0].sql.push_str("\n-- edited after it was applied");
    "sha256:edited".clone_into(&mut files[0].checksum);
    files.push(file(3, "next", "CREATE TABLE next_one (id BIGINT);"));
    let err = store.apply_app_migrations(&files).await.unwrap_err();
    assert_eq!(err.code, "migration_changed", "{}", err.message);
    assert!(
        err.message.contains("0001_ledger.sql") && err.message.contains("sha256:edited"),
        "{}",
        err.message
    );
    assert_eq!(recorded(&store).await, [1, 2]);
    store.close().await;
}

/// Replicas booting at once: each file runs once (a second `CREATE TABLE` would fail).
async fn replicas_booting_together_apply_each_file_once(url: &str) {
    let boots = (0..6).map(|_| {
        let url = url.to_owned();
        tokio::spawn(async move {
            let store = SqlStore::connect(&url).await.unwrap();
            let ran = store.apply_app_migrations(&ledger()).await;
            (store, ran)
        })
    });
    let mut applied = 0;
    let mut stores = Vec::new();
    for boot in futures::future::join_all(boots).await {
        let (store, ran) = boot.unwrap();
        applied += ran.unwrap().len();
        stores.push(store);
    }
    assert_eq!(applied, 2);
    assert_eq!(
        rows(&stores[0], "SELECT name FROM mig_log ORDER BY turn").await,
        json!([{ "name": "ledger" }, { "name": "amount" }])
    );
    assert_eq!(recorded(&stores[0]).await, [1, 2]);
    for store in stores {
        store.close().await;
    }
}

fn temp_sqlite(tag: &str) -> (std::path::PathBuf, String) {
    let path =
        std::env::temp_dir().join(format!("blok-appmig-{tag}-{}.sqlite", std::process::id()));
    for suffix in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
    }
    (
        path.clone(),
        format!("sqlite://{}?mode=rwc", path.display()),
    )
}

/// `NNNN_name.postgres.sql` runs on Postgres only and `NNNN_name.sqlite.sql` on SQLite only; on
/// the other database each is recorded with nothing run (its SQL would not parse there).
async fn a_dialect_file_runs_on_its_database_only(url: &str, postgres: bool) {
    let store = SqlStore::connect(url).await.unwrap();
    let mut files = vec![file(
        1,
        "notes",
        "CREATE TABLE notes (id BIGINT PRIMARY KEY);",
    )];
    let mut pg = file(
        2,
        "lock",
        "DO $$ BEGIN EXECUTE 'CREATE TABLE ran_on (db TEXT)'; EXECUTE 'INSERT INTO ran_on VALUES (''postgres'')'; END $$;",
    );
    "0002_lock.postgres.sql".clone_into(&mut pg.name);
    let mut lite = file(
        3,
        "lock",
        "CREATE TABLE ran_on_lite (db TEXT); INSERT INTO ran_on_lite VALUES ('sqlite');",
    );
    "0003_lock.sqlite.sql".clone_into(&mut lite.name);
    files.extend([pg, lite]);
    let ran = store.apply_app_migrations(&files).await.unwrap();
    assert_eq!(ran.len(), 3, "{ran:?}");
    assert_eq!(recorded(&store).await, [1, 2, 3]);
    let table = if postgres { "ran_on" } else { "ran_on_lite" };
    let db = if postgres { "postgres" } else { "sqlite" };
    assert_eq!(
        rows(&store, &format!("SELECT db FROM {table}")).await,
        json!([{ "db": db }])
    );
    let again = store.apply_app_migrations(&files).await.unwrap();
    assert_eq!(again.len(), 0, "a second boot applied {again:?}");
    store.close().await;
}

#[tokio::test]
async fn sqlite_app_migrations() {
    for (tag, case) in [
        ("order", 0),
        ("rollback", 1),
        ("changed", 2),
        ("replicas", 3),
        ("dialect", 4),
    ] {
        let (path, url) = temp_sqlite(tag);
        match case {
            0 => applies_in_order_once(&url).await,
            1 => a_failed_file_is_rolled_back_and_stops_the_rest(&url).await,
            2 => a_changed_applied_file_stops_before_applying_anything(&url).await,
            3 => replicas_booting_together_apply_each_file_once(&url).await,
            _ => a_dialect_file_runs_on_its_database_only(&url, false).await,
        }
        let _ = std::fs::remove_file(path);
    }
}

/// A fresh schema of the configured Postgres for each case, dropped after.
#[tokio::test]
async fn postgres_app_migrations_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let admin = SqlStore::connect(&dsn).await.unwrap();
    for case in 0..5 {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let schema = format!("blok_appmig_{case}_{nanos}");
        rows(&admin, &format!("CREATE SCHEMA {schema}")).await;
        let sep = if dsn.contains('?') { '&' } else { '?' };
        let url = format!("{dsn}{sep}options=-c%20search_path%3D{schema}");
        match case {
            0 => applies_in_order_once(&url).await,
            1 => a_failed_file_is_rolled_back_and_stops_the_rest(&url).await,
            2 => a_changed_applied_file_stops_before_applying_anything(&url).await,
            3 => replicas_booting_together_apply_each_file_once(&url).await,
            _ => a_dialect_file_runs_on_its_database_only(&url, true).await,
        }
        rows(&admin, &format!("DROP SCHEMA {schema} CASCADE")).await;
    }
    admin.close().await;
}
