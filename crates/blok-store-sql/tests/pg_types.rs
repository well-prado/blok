//! ADR 0020: `ctx.sql` reads the Postgres columns sqlx's Any driver refuses. Times arrive as ISO
//! 8601 text, `numeric`, `uuid` and enums as their exact text, `jsonb` and arrays as JSON values;
//! in a list, a transaction block and a `db.read` read alike.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use blok_engine::{SqlExpect, SqlGateway, SqlStatement};
use blok_store_sql::SqlStore;
use serde_json::{Value, json};

fn st(sql: &str, params: Value) -> SqlStatement {
    let params = match params {
        Value::Array(params) => params,
        one => vec![one],
    };
    SqlStatement {
        sql: sql.into(),
        params,
        expect: None,
    }
}

fn row(t: &str) -> Value {
    json!({
        "id": 1,
        "at": "2026-12-17T12:34:56.789+00:00",
        "day": "2026-12-17",
        "doc": {"a": [1, {"b": null}]},
        "price": "1234.50",
        "ref": "6f1c1b1e-0000-4000-8000-000000000001",
        "tags": ["x", "y"],
        "mood": "ok",
        "note": "hi",
        "table": t,
    })
}

async fn setup(store: &SqlStore, t: &str) {
    store
        .run(&[
            st(&format!("DROP TABLE IF EXISTS {t}"), json!([])),
            st(&format!("DROP TYPE IF EXISTS {t}_mood"), json!([])),
            st(
                &format!("CREATE TYPE {t}_mood AS ENUM ('ok', 'sad')"),
                json!([]),
            ),
            st(
                &format!(
                    "CREATE TABLE {t} (id bigint PRIMARY KEY, at timestamptz NOT NULL, \
                     day date NOT NULL, doc jsonb NOT NULL, price numeric(12,2) NOT NULL, \
                     ref uuid NOT NULL, tags text[] NOT NULL, mood {t}_mood NOT NULL, note text, \
                     \"table\" text)"
                ),
                json!([]),
            ),
        ])
        .await
        .unwrap();
}

#[tokio::test]
async fn postgres_reads_times_json_numeric_uuid_arrays_and_enums_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let store = SqlStore::connect(&dsn).await.unwrap();
    let t = format!("pg_types_{}", std::process::id());
    setup(&store, &t).await;
    let want = row(&t);

    // A write that returns the row, checked by `expect`, ending in a `--` comment.
    let mut insert = st(
        &format!(
            "INSERT INTO {t} VALUES ($1, '2026-12-17 12:34:56.789+00', '2026-12-17', \
             '{{\"a\": [1, {{\"b\": null}}]}}', 1234.50, '6f1c1b1e-0000-4000-8000-000000000001', \
             ARRAY['x','y'], 'ok', $2, $3) RETURNING * -- the new row"
        ),
        json!([1, "hi", t]),
    );
    insert.expect = Some(SqlExpect { rows: 1 });
    let got = store.run(&[insert]).await.unwrap();
    assert_eq!(Value::Object(got[0].rows[0].clone()), want);

    let select = st(&format!("SELECT * FROM {t} WHERE id = $1;"), json!([1]));
    let got = store.run(std::slice::from_ref(&select)).await.unwrap();
    assert_eq!(Value::Object(got[0].rows[0].clone()), want);

    // `db.read` (read-only connections) and a transaction block read it the same way.
    let got = store.read(std::slice::from_ref(&select)).await.unwrap();
    assert_eq!(Value::Object(got[0].rows[0].clone()), want);
    let tx = store.begin().await.unwrap();
    let got = tx.run(std::slice::from_ref(&select), false).await.unwrap();
    assert_eq!(Value::Object(got[0].rows[0].clone()), want);
    let got = tx.run(std::slice::from_ref(&select), true).await.unwrap();
    assert_eq!(Value::Object(got[0].rows[0].clone()), want);
    tx.commit(None).await.unwrap();

    // A write led by a `WITH` that locks the row it changes.
    let update = st(
        &format!(
            "WITH chosen AS (SELECT id FROM {t} WHERE id = $1 FOR UPDATE) \
             UPDATE {t} SET day = day + 1 FROM chosen WHERE {t}.id = chosen.id \
             RETURNING {t}.day, {t}.at, {t}.id"
        ),
        json!([1]),
    );
    let got = store.run(&[update]).await.unwrap();
    assert_eq!(
        Value::Object(got[0].rows[0].clone()),
        json!({"day": "2026-12-18", "at": want["at"], "id": 1})
    );

    // A statement the database refuses still fails with its own error.
    let missing = st(&format!("SELECT at FROM {t}_missing"), json!([]));
    let err = store.run(&[missing]).await.unwrap_err();
    assert!(err.message.contains("does not exist"), "{}", err.message);

    store
        .run(&[
            st(&format!("DROP TABLE {t}"), json!([])),
            st(&format!("DROP TYPE {t}_mood"), json!([])),
        ])
        .await
        .unwrap();
}

/// BLOK-237: a statement first run while another transaction holds its table waits for it and is
/// read like any other, alone, in a transaction and in a read; one whose own transaction holds the
/// table does not wait for itself.
#[tokio::test]
async fn a_statement_first_run_on_a_locked_table_waits_and_reads_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let t = format!("pg_locked_{}", std::process::id());
    let owner = SqlStore::connect(&dsn).await.unwrap();
    let make = [
        st(&format!("DROP TABLE IF EXISTS {t}"), json!([])),
        st(
            &format!("CREATE TABLE {t} (id bigint, at timestamptz, doc jsonb)"),
            json!([]),
        ),
        st(
            &format!("INSERT INTO {t} VALUES (1, '2026-12-17 12:34:56+00', '{{\"a\": 1}}')"),
            json!([]),
        ),
    ];
    owner.run(&make).await.unwrap();
    let want = json!({ "id": 1, "at": "2026-12-17T12:34:56+00:00", "doc": { "a": 1 } });
    let select = st(
        &format!("-- by id\nSELECT id, at, doc FROM {t} WHERE id = $1 -- one"),
        json!([1]),
    );

    for how in ["run", "read", "transaction"] {
        // A new store has not described the statement yet.
        let store = SqlStore::connect(&dsn).await.unwrap();
        let lock = owner.begin().await.unwrap();
        let hold = st(
            &format!("LOCK TABLE {t} IN ACCESS EXCLUSIVE MODE"),
            json!([]),
        );
        lock.run(&[hold], false).await.unwrap();
        let one = std::slice::from_ref(&select);
        let reads = async {
            match how {
                "run" => store.run(one).await,
                "read" => store.read(one).await,
                _ => {
                    let tx = store.begin().await?;
                    let got = tx.run(one, false).await;
                    tx.commit(None).await?;
                    got
                }
            }
        };
        let release = async {
            tokio::time::sleep(std::time::Duration::from_millis(400)).await;
            lock.commit(None).await.unwrap();
        };
        let (got, ()) = tokio::join!(reads, release);
        let got = got.unwrap_or_else(|e| panic!("{how}: {}", e.message));
        assert_eq!(Value::Object(got[0].rows[0].clone()), want, "{how}");
    }

    // The lock is the transaction's own: it answers at once, with columns the driver reads.
    let store = SqlStore::connect(&dsn).await.unwrap();
    let tx = store.begin().await.unwrap();
    let alter = st(&format!("ALTER TABLE {t} ADD COLUMN n bigint"), json!([]));
    tx.run(&[alter], false).await.unwrap();
    let ids = [st(&format!("SELECT id, n FROM {t}"), json!([]))];
    let own = tokio::time::timeout(std::time::Duration::from_secs(5), tx.run(&ids, false));
    let got = own.await.unwrap().unwrap();
    assert_eq!(got[0].rows[0]["id"], 1);
    tx.commit(None).await.unwrap();
    let drop = st(&format!("DROP TABLE {t}"), json!([]));
    owner.run(&[drop]).await.unwrap();
}

/// BLOK-279: a null or a text goes to a column of any type, alone and in a list, and a value
/// Postgres cannot read as that type is still refused.
#[tokio::test]
async fn a_null_and_a_text_take_the_columns_type_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let store = SqlStore::connect(&dsn).await.unwrap();
    let t = format!("pg_nulls_{}", std::process::id());
    let make = [
        st(&format!("DROP TABLE IF EXISTS {t}"), json!([])),
        st(
            &format!(
                "CREATE TABLE {t} (id integer, port integer, at timestamptz, ref uuid, doc jsonb, ok boolean, tags text[])"
            ),
            json!([]),
        ),
    ];
    store.run(&make).await.unwrap();
    let insert = format!(
        "INSERT INTO {t} VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id, port, at, ref, doc, ok, tags"
    );
    let nulls = st(&insert, json!([1, null, null, null, null, null, null]));
    let ref_ = "6f1c1b1e-0000-4000-8000-000000000001";
    let texts = st(
        &insert,
        json!([2, null, "2026-12-24T10:00:00Z", ref_, null, true, null]),
    );
    let got = store.run(&[nulls.clone(), texts, nulls]).await.unwrap();
    let empty = json!({ "id": 1, "port": null, "at": null, "ref": null, "doc": null, "ok": null, "tags": null });
    assert_eq!(Value::Object(got[0].rows[0].clone()), empty);
    assert_eq!(Value::Object(got[2].rows[0].clone()), empty);
    assert_eq!(
        Value::Object(got[1].rows[0].clone()),
        json!({ "id": 2, "port": null, "at": "2026-12-24T10:00:00+00:00", "ref": ref_, "doc": null, "ok": true, "tags": null })
    );
    // No RETURNING, and a filter that is off while its parameter is null.
    let update = st(
        &format!("UPDATE {t} SET port = $1 WHERE id = $2"),
        json!([null, 1]),
    );
    assert_eq!(store.run(&[update]).await.unwrap()[0].rows_affected, 2);
    let filter = format!("SELECT id FROM {t} WHERE ($1::integer IS NULL OR id = $1) ORDER BY id");
    let all = store.read(&[st(&filter, json!([null]))]).await.unwrap();
    assert_eq!(all[0].rows.len(), 3);

    let bad = st(
        &insert,
        json!([3, null, "yesterday-ish", null, null, null, null]),
    );
    let err = store.run(&[bad]).await.unwrap_err();
    assert!(!err.retryable, "{err:?}");
    let drop = st(&format!("DROP TABLE {t}"), json!([]));
    store.run(&[drop]).await.unwrap();
}

#[tokio::test]
async fn a_with_that_writes_returns_the_columns_the_driver_refuses_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let store = SqlStore::connect(&dsn).await.unwrap();
    let t = format!("pg_with_{}", std::process::id());
    let ddl = format!("CREATE TABLE {t} (id integer PRIMARY KEY, doc jsonb, at timestamptz)");
    store.run(&[st(&ddl, json!([]))]).await.unwrap();
    // The write is in the WITH and the statement reads what it returned.
    let sql = format!(
        "-- adds one\nWITH added AS (INSERT INTO {t} VALUES ($1, '{{\"n\": 1}}', '2026-12-24 10:00Z') \
         RETURNING *) -- the new row\nSELECT id, doc, at FROM added"
    );
    let want = json!({ "id": 1, "doc": { "n": 1 }, "at": "2026-12-24T10:00:00+00:00" });
    let out = store.run(&[st(&sql, json!([1]))]).await.unwrap();
    assert_eq!(json!(out[0].rows), json!([want]));
    // A write in the WITH, a recursive one, and a write after it.
    let sql = format!(
        "WITH RECURSIVE n(i) AS (SELECT 2 UNION ALL SELECT i + 1 FROM n WHERE i < 4), \
         gone AS (DELETE FROM {t} RETURNING doc) \
         INSERT INTO {t} (id, doc) SELECT i, (SELECT doc FROM gone) FROM n RETURNING id, doc;"
    );
    let out = store.run(&[st(&sql, json!([]))]).await.unwrap();
    let want: Vec<Value> = (2..5)
        .map(|id| json!({ "id": id, "doc": { "n": 1 } }))
        .collect();
    assert_eq!(json!(out[0].rows), json!(want));
    let left = format!("SELECT count(*) AS n FROM {t}");
    let out = store.run(&[st(&left, json!([]))]).await.unwrap();
    assert_eq!(json!(out[0].rows), json!([{ "n": 3 }]));
    let drop = format!("DROP TABLE {t}");
    store.run(&[st(&drop, json!([]))]).await.unwrap();
}

/// BLOK-711: a whole number goes to a function that takes only `integer`, as `blokctl check --db`
/// says it does; one with a fraction is not rounded to get in.
#[tokio::test]
async fn a_whole_number_takes_the_type_the_statement_asks_for_when_dsn_configured() {
    let Ok(dsn) = std::env::var("BLOK_TEST_POSTGRES_URL") else {
        return;
    };
    let store = SqlStore::connect(&dsn).await.unwrap();
    let ask = |params: Value| {
        st(
            "SELECT extract(epoch FROM make_interval(mins => $1))::integer AS seconds, $2 || '!' AS said",
            params,
        )
    };
    let got = store.read(&[ask(json!([90, "ok"]))]).await.unwrap();
    assert_eq!(
        Value::Object(got[0].rows[0].clone()),
        json!({ "seconds": 5_400, "said": "ok!" })
    );
    assert!(store.read(&[ask(json!([1.5, "ok"]))]).await.is_err());
    // Too big for the type it takes: refused, not cut.
    assert!(
        store
            .read(&[ask(json!([9_000_000_000_i64, "ok"]))])
            .await
            .is_err()
    );
}
