//! What an ended run stored besides its input, read and replaced so it loses the values the
//! redactor hides (BLOK-310, ADR 0030 addendum).

use blok_domain::BlokError;
use blok_engine::RunValues;
use serde_json::Value;
use sqlx::any::AnyArguments;
use sqlx::query::Query;
use sqlx::{Any, AnyConnection, AssertSqlSafe, Row};

use crate::journal::{OUTPUT, sealed_json, signal_place, undo_place};
use crate::seal::{JournalSeal, Place, opened};
use crate::store::{map_json_err, map_sql_err};

/// The run ended, so nothing resumes it.
const ENDED: &str = "EXISTS (SELECT 1 FROM blok_runs r WHERE r.run_id = $2
    AND r.status IN ('completed', 'failed', 'compensated', 'abandoned', 'cancelled'))";

/// Each query reads `(k, place, v)`: the row's key, what its seal is bound to, and its value.
pub(crate) async fn stored(
    conn: &mut AnyConnection,
    seal: Option<&JournalSeal>,
    run_id: &str,
) -> Result<RunValues, BlokError> {
    let output = "SELECT run_id AS k, '' AS place, output_json AS v FROM blok_runs
        WHERE run_id = $1 AND output_json IS NOT NULL";
    let output = read(conn, output, run_id, |raw, key, _| {
        opened(seal, &Place::of_run(key, OUTPUT), raw)
    });
    let output = output.await?.pop().map(|(_, value)| value);
    let steps = "SELECT step_key AS k, '' AS place, output_json AS v FROM blok_run_steps
        WHERE run_id = $1";
    let steps = read(conn, steps, run_id, |raw, key, _| {
        opened(seal, &Place::of_step(run_id, key), raw)
    });
    let steps = steps.await?;
    let undos = "SELECT step_key AS k, '' AS place, payload_json AS v FROM blok_run_undos
        WHERE run_id = $1";
    let undos = read(conn, undos, run_id, |raw, key, _| {
        opened(seal, &undo_place(run_id, key), raw)
    });
    let undos = undos.await?;
    let signals = "SELECT dedupe_key AS k, name AS place, payload_json AS v FROM blok_run_signals
        WHERE run_id = $1";
    let signals = read(conn, signals, run_id, |raw, _, name| {
        opened(seal, &signal_place(run_id, name), raw)
    });
    let signals = signals.await?;
    // `run/start@1` names a child after its run and step, so the starts find them by primary key.
    let children = "SELECT DISTINCT c.run_id AS k, '' AS place, c.output_json AS v
        FROM blok_run_events e JOIN blok_runs c ON c.run_id = e.run_id || ':' || e.step_key
        WHERE e.run_id = $1 AND e.kind = 'started' AND c.parent_run_id = $1
          AND c.status = 'completed' AND c.output_json IS NOT NULL";
    let children = read(conn, children, run_id, |raw, child, _| {
        opened(seal, &Place::of_run(child, OUTPUT), raw)
    });
    Ok(RunValues {
        output,
        steps,
        undos,
        signals,
        children: children.await?,
    })
}

/// The steps the run finished, oldest first, until they add up to `max` bytes as stored, and every
/// failure that stands (`FAILED_FOR_GOOD`), which add up first.
pub(crate) async fn finished(
    conn: &mut AnyConnection,
    seal: Option<&JournalSeal>,
    run_id: &str,
    max: i64,
    postgres: bool,
) -> Result<Vec<(String, Value)>, BlokError> {
    let sql = if postgres {
        "SELECT k, '' AS place, v FROM (SELECT step_key AS k, output_json AS v, at_ms,
            SUM(OCTET_LENGTH(output_json)) OVER (ORDER BY step_key NOT LIKE '%~failed', at_ms, step_key) AS upto
            FROM blok_run_steps WHERE run_id = $1) s WHERE upto <= $2 OR k LIKE '%~failed' ORDER BY at_ms, k"
    } else {
        "SELECT k, '' AS place, v FROM (SELECT step_key AS k, output_json AS v, at_ms,
            SUM(LENGTH(CAST(output_json AS BLOB))) OVER (ORDER BY step_key NOT LIKE '%~failed', at_ms, step_key) AS upto
            FROM blok_run_steps WHERE run_id = $1) s WHERE upto <= $2 OR k LIKE '%~failed' ORDER BY at_ms, k"
    };
    let query = sqlx::query(sql).bind(run_id).bind(max);
    values(conn, query, |raw, key, _| {
        opened(seal, &Place::of_step(run_id, key), raw)
    })
    .await
}

async fn read(
    conn: &mut AnyConnection,
    sql: &'static str,
    run_id: &str,
    open: impl Fn(String, &str, &str) -> Result<String, BlokError>,
) -> Result<Vec<(String, Value)>, BlokError> {
    values(conn, sqlx::query(sql).bind(run_id), open).await
}

async fn values(
    conn: &mut AnyConnection,
    query: Query<'_, Any, AnyArguments>,
    open: impl Fn(String, &str, &str) -> Result<String, BlokError>,
) -> Result<Vec<(String, Value)>, BlokError> {
    let err = |e: sqlx::Error| map_sql_err("stored_values", &e);
    let rows = query.fetch_all(conn).await.map_err(err)?;
    rows.iter()
        .map(|row| {
            let text = |col: &str| row.try_get::<String, _>(col).map_err(err);
            let (key, place) = (text("k")?, text("place")?);
            let raw = open(text("v")?, &key, &place)?;
            let value =
                serde_json::from_str(&raw).map_err(|e| map_json_err("stored_values", &e))?;
            Ok((key, value))
        })
        .collect()
}

pub(crate) async fn replace(
    conn: &mut AnyConnection,
    seal: Option<&JournalSeal>,
    run_id: &str,
    values: &RunValues,
) -> Result<(), BlokError> {
    if let Some(output) = &values.output {
        let json = sealed_json(seal, &Place::of_run(run_id, OUTPUT), output)?;
        let set = "UPDATE blok_runs SET output_json = $1 WHERE run_id = $3";
        write(conn, set, &json, run_id, run_id).await?;
    }
    for (key, value) in &values.steps {
        let json = sealed_json(seal, &Place::of_step(run_id, key), value)?;
        let set = "UPDATE blok_run_steps SET output_json = $1 WHERE run_id = $2 AND step_key = $3";
        write(conn, set, &json, run_id, key).await?;
    }
    for (key, value) in &values.undos {
        let json = sealed_json(seal, &undo_place(run_id, key), value)?;
        let set = "UPDATE blok_run_undos SET payload_json = $1 WHERE run_id = $2 AND step_key = $3";
        write(conn, set, &json, run_id, key).await?;
    }
    for (key, value) in &values.signals {
        let name: Option<String> = sqlx::query_scalar(
            "SELECT name FROM blok_run_signals WHERE run_id = $1 AND dedupe_key = $2",
        )
        .bind(run_id)
        .bind(key)
        .fetch_optional(&mut *conn)
        .await
        .map_err(|e| map_sql_err("redact_finished.signal", &e))?;
        let Some(name) = name else { continue };
        let json = sealed_json(seal, &signal_place(run_id, &name), value)?;
        let set =
            "UPDATE blok_run_signals SET payload_json = $1 WHERE run_id = $2 AND dedupe_key = $3";
        write(conn, set, &json, run_id, key).await?;
    }
    for (child, output) in &values.children {
        let json = sealed_json(seal, &Place::of_run(child, OUTPUT), output)?;
        let set = "UPDATE blok_runs SET output_json = $1
            WHERE run_id = $3 AND parent_run_id = $2 AND status = 'completed'";
        write(conn, set, &json, run_id, child).await?;
    }
    Ok(())
}

/// Runs `set` (`$1` the value, `$2` the run, `$3` the row's key) while the run stays ended.
async fn write(
    conn: &mut AnyConnection,
    set: &'static str,
    json: &str,
    run_id: &str,
    key: &str,
) -> Result<(), BlokError> {
    sqlx::query(AssertSqlSafe(format!("{set} AND {ENDED}")))
        .bind(json)
        .bind(run_id)
        .bind(key)
        .execute(conn)
        .await
        .map_err(|e| map_sql_err("redact_finished", &e))?;
    Ok(())
}
