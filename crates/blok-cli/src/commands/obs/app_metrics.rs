//! The app's own gauges (CORE-7): blok.json `observability.metrics` names queries of `queries/`,
//! run read-only on the project database each time `/metrics` is scraped. The column `value` is
//! the gauge and every other column a label.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use blok_engine::{Logger, SqlGateway, SqlStatement};
use blok_server::metrics::{Collector, Family};
use futures::future::join_all;
use serde_json::{Map, Value};

use crate::project::AppMetric;

/// Under the 2 s a scrape gives a collector, so one slow query leaves out only itself.
const QUERY_TIMEOUT: Duration = Duration::from_millis(1_500);
/// Series one metric may have: a label with an unbounded value must not fill Prometheus.
const MAX_ROWS: usize = 100;
/// The column that is the gauge.
const VALUE: &str = "value";

/// What is wrong with the metrics, against the app's `queries` by name.
pub fn problems(metrics: &[AppMetric], queries: &BTreeMap<String, String>) -> Vec<String> {
    let mut names = BTreeSet::new();
    metrics
        .iter()
        .filter_map(|metric| {
            let why = if !names.insert(metric.name.as_str()) {
                Some("is there twice".to_owned())
            } else if !is_metric_name(&metric.name) {
                Some(
                    "is not a metric name: lowercase letters, digits and _, not starting with a digit or with blok_"
                        .to_owned(),
                )
            } else {
                query_problem(&metric.query, queries)
            };
            why.map(|why| format!("blok.json observability.metrics \"{}\": {why}.", metric.name))
        })
        .collect()
}

fn query_problem(name: &str, queries: &BTreeMap<String, String>) -> Option<String> {
    let Some(text) = queries.get(name) else {
        return Some(format!("there is no queries/{name}.sql"));
    };
    match blok_engine::queries::parse(text) {
        Err(why) => Some(format!("queries/{name}.sql: {why}")),
        Ok(query) if !query.params.is_empty() => Some(format!(
            "queries/{name}.sql takes the parameters {}, and a scrape has none to give",
            query.params.join(", ")
        )),
        Ok(_) => None,
    }
}

fn is_metric_name(name: &str) -> bool {
    !name.starts_with("blok_") && !name.starts_with(|c: char| c.is_ascii_digit()) && is_word(name)
}

fn is_word(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

struct Watched {
    metric: AppMetric,
    statement: SqlStatement,
    /// Its last scrape failed: one log line when it breaks, none until it works again.
    down: AtomicBool,
}

/// The gauges of `metrics`, read from `db` at scrape time. A query that fails or is slow has no
/// samples, and `blok_app_metric_up` 0.
pub fn collector(
    metrics: &[AppMetric],
    queries: &BTreeMap<String, String>,
    db: Arc<dyn SqlGateway>,
    log: Arc<dyn Logger>,
    service: String,
) -> Collector {
    let watched: Arc<Vec<Watched>> = Arc::new(
        metrics
            .iter()
            .filter_map(|metric| {
                let sql = queries.get(&metric.query)?.trim().trim_end_matches(';');
                Some(Watched {
                    metric: metric.clone(),
                    statement: SqlStatement {
                        sql: format!("SELECT * FROM (\n{sql}\n) AS app_metric LIMIT {MAX_ROWS}"),
                        params: Vec::new(),
                        expect: None,
                    },
                    down: AtomicBool::new(false),
                })
            })
            .collect(),
    );
    Arc::new(move || {
        let (watched, db, log) = (Arc::clone(&watched), Arc::clone(&db), Arc::clone(&log));
        let service = service.clone();
        Box::pin(async move {
            let read = join_all(watched.iter().map(|w| scrape(w, db.as_ref(), log.as_ref()))).await;
            render(&service, &watched, &read)
        })
    })
}

type Rows = Vec<Map<String, Value>>;

async fn scrape(watched: &Watched, db: &dyn SqlGateway, log: &dyn Logger) -> Option<Rows> {
    let statements = std::slice::from_ref(&watched.statement);
    let read = match tokio::time::timeout(QUERY_TIMEOUT, db.read(statements)).await {
        Ok(Ok(results)) => Ok(results.into_iter().next().unwrap_or_default().rows),
        Ok(Err(err)) => Err(err.message),
        Err(_) => Err(format!("took longer than {} ms", QUERY_TIMEOUT.as_millis())),
    };
    let read = read.and_then(|rows| match rows.first() {
        Some(row) if !row.contains_key(VALUE) => Err(format!("has no column \"{VALUE}\"")),
        _ => Ok(rows),
    });
    let was_down = watched.down.swap(read.is_err(), Ordering::Relaxed);
    if let Err(why) = &read
        && !was_down
    {
        let AppMetric { name, query, .. } = &watched.metric;
        log.error(&format!("metric {name}: queries/{query}.sql: {why}"));
    }
    read.ok()
}

fn render(service: &str, watched: &[Watched], read: &[Option<Rows>]) -> String {
    let mut out = String::new();
    for (w, rows) in watched.iter().zip(read) {
        let Some(rows) = rows else { continue };
        let help = match &w.metric.help {
            Some(help) => help.replace(['\n', '\\'], " "),
            None => format!("queries/{}.sql", w.metric.query),
        };
        let mut family = Family::new(&mut out, service, &w.metric.name, "gauge", &help);
        for row in rows {
            let Some(value) = row.get(VALUE).and_then(number) else {
                continue;
            };
            let labels: Vec<(&str, String)> = row
                .iter()
                .filter(|(name, _)| *name != VALUE && *name != "service" && is_word(name))
                .map(|(name, value)| (name.as_str(), text(value)))
                .collect();
            let labels: Vec<(&str, &str)> = labels.iter().map(|(n, v)| (*n, v.as_str())).collect();
            family.sample(&labels, value);
        }
    }
    let mut up = Family::new(
        &mut out,
        service,
        "blok_app_metric_up",
        "gauge",
        "1 when the query of an app metric (blok.json observability.metrics) answered this scrape.",
    );
    for (w, rows) in watched.iter().zip(read) {
        let answered = if rows.is_some() { 1.0 } else { 0.0 };
        up.sample(&[("metric", &w.metric.name)], answered);
    }
    out
}

/// A count or a sum: Postgres' `numeric` arrives as text.
fn number(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse().ok(),
        Value::Bool(b) => Some(f64::from(u8::from(*b))),
        _ => None,
    }
}

fn text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use blok_store_sql::SqlStore;

    use super::*;

    fn metric(name: &str, query: &str) -> AppMetric {
        AppMetric {
            name: name.to_owned(),
            query: query.to_owned(),
            help: None,
        }
    }

    fn queries(files: &[(&str, &str)]) -> BTreeMap<String, String> {
        files
            .iter()
            .map(|(name, sql)| ((*name).to_owned(), (*sql).to_owned()))
            .collect()
    }

    #[derive(Default)]
    struct Lines(Mutex<Vec<String>>);

    impl Logger for Lines {
        fn info(&self, _message: &str) {}
        fn error(&self, message: &str) {
            self.0.lock().unwrap().push(message.to_owned());
        }
    }

    #[test]
    fn a_metric_names_a_query_without_parameters() {
        let files = queries(&[("ok", "SELECT 1 AS value"), ("by", "SELECT :id AS value")]);
        assert_eq!(
            problems(&[metric("payments_unknown", "ok")], &files),
            Vec::<String>::new()
        );
        for (bad, why) in [
            (metric("a", "none"), "there is no queries/none.sql"),
            (metric("a", "by"), "takes the parameters id"),
            (metric("Bad-Name", "ok"), "not a metric name"),
            (metric("blok_mine", "ok"), "not a metric name"),
        ] {
            let found = problems(&[bad], &files);
            assert!(found.len() == 1 && found[0].contains(why), "{found:?}");
        }
        let twice = problems(&[metric("a", "ok"), metric("a", "ok")], &files);
        assert!(twice[0].contains("twice"), "{twice:?}");
    }

    #[tokio::test]
    async fn queries_become_gauges_and_never_write() {
        let db = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
        let setup = |sql: &str| SqlStatement {
            sql: sql.to_owned(),
            params: vec![],
            expect: None,
        };
        db.run(&[
            setup("CREATE TABLE payments (id INTEGER PRIMARY KEY, status TEXT, method TEXT)"),
            setup("INSERT INTO payments (status, method) VALUES ('unknown', 'pix'), ('unknown', 'pix'), ('unknown', 'card'), ('paid', 'pix')"),
        ])
        .await
        .unwrap();
        let files = queries(&[
            (
                "ops/unknown",
                "SELECT method, count(*) AS value FROM payments WHERE status = 'unknown' GROUP BY method ORDER BY method; ",
            ),
            (
                "ops/none",
                "SELECT count(*) AS value FROM payments WHERE status = 'broken' -- none",
            ),
            ("ops/writes", "DELETE FROM payments RETURNING id AS value"),
            ("ops/novalue", "SELECT 1 AS n"),
        ]);
        let metrics = [
            metric("payments_unknown", "ops/unknown"),
            metric("payments_broken", "ops/none"),
            metric("payments_deleted", "ops/writes"),
            metric("payments_novalue", "ops/novalue"),
        ];
        let log = Arc::new(Lines::default());
        let collect = collector(
            &metrics,
            &files,
            Arc::clone(&db) as Arc<dyn SqlGateway>,
            Arc::clone(&log) as Arc<dyn Logger>,
            "gw".to_owned(),
        );
        let text = collect().await;
        for line in [
            "# TYPE payments_unknown gauge",
            "payments_unknown{service=\"gw\",method=\"card\"} 1",
            "payments_unknown{service=\"gw\",method=\"pix\"} 2",
            "payments_broken{service=\"gw\"} 0",
            "blok_app_metric_up{service=\"gw\",metric=\"payments_unknown\"} 1",
            "blok_app_metric_up{service=\"gw\",metric=\"payments_deleted\"} 0",
            "blok_app_metric_up{service=\"gw\",metric=\"payments_novalue\"} 0",
        ] {
            assert!(text.contains(line), "missing {line} in\n{text}");
        }
        // Read again: nothing was deleted, and the broken ones are logged once.
        assert!(collect().await.contains("method=\"pix\"} 2"));
        let lines = log.0.lock().unwrap().clone();
        assert_eq!(lines.len(), 2, "{lines:?}");
    }
}
