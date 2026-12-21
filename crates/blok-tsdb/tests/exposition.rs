#![allow(unknown_lints, clippy::assert_is_empty)]
//! The exposition parser on a BLOK `/metrics` body (names from blok-server's metrics.rs).

#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::float_cmp,
    clippy::cast_precision_loss,
    clippy::cast_possible_wrap,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use blok_tsdb::{Labels, TsdbError, parse_exposition};

const BLOK_METRICS: &str = r#"# HELP blok_workflow_runs_total Workflow runs by status.
# TYPE blok_workflow_runs_total counter
blok_workflow_runs_total{service="gw",workflow="pay",status="ok"} 1
blok_workflow_runs_total{service="gw",workflow="pay",status="error",code="card_declined"} 1
# HELP blok_workflow_duration_ms Workflow duration.
# TYPE blok_workflow_duration_ms histogram
blok_workflow_duration_ms_bucket{service="gw",workflow="pay",le="5"} 0
blok_workflow_duration_ms_bucket{service="gw",workflow="pay",le="1000"} 2
blok_workflow_duration_ms_bucket{service="gw",workflow="pay",le="+Inf"} 3
blok_workflow_duration_ms_sum{service="gw",workflow="pay"} 1200.500
blok_workflow_duration_ms_count{service="gw",workflow="pay"} 3
blok_step_retries_total{service="gw",workflow="pay",step="charge",node="psp/charge@1"} 2
blok_sql_duration_ms_bucket{service="gw",op="run",status="ok",le="1"} 1
# TYPE blok_x gauge
blok_x{service="gw",a="b\"c",path="C:\\tmp",msg="line\nnext"} 2
blok_process_uptime_seconds{service="gw"} 12.5 1700000000000
# TYPE rpc_latency summary
rpc_latency{quantile="0.99"} NaN
rpc_latency_sum -Inf
rpc_latency_count +Inf
weird_spacing { a = "1" , b="2", } 3e-2
om_exemplar_total{a="1"} 4 # {trace_id="abc"} 1.0
# EOF
"#;

fn get<'a>(
    rows: &'a [(Labels, f64, Option<i64>)],
    name: &str,
    pairs: &[(&str, &str)],
) -> &'a (Labels, f64, Option<i64>) {
    rows.iter()
        .find(|(l, _, _)| {
            l.get("__name__").map(String::as_str) == Some(name)
                && pairs
                    .iter()
                    .all(|(k, v)| l.get(*k).map(String::as_str) == Some(*v))
        })
        .unwrap_or_else(|| panic!("no {name} {pairs:?}"))
}

#[test]
fn parses_a_blok_metrics_body() {
    let rows = parse_exposition(BLOK_METRICS).unwrap();
    assert_eq!(rows.len(), 16);
    let runs = get(&rows, "blok_workflow_runs_total", &[("status", "error")]);
    assert_eq!(runs.0.get("code").unwrap(), "card_declined");
    assert_eq!(runs.1, 1.0);
    let inf = get(&rows, "blok_workflow_duration_ms_bucket", &[("le", "+Inf")]);
    assert_eq!(inf.1, 3.0);
    assert_eq!(get(&rows, "blok_workflow_duration_ms_sum", &[]).1, 1200.5);
    let x = get(&rows, "blok_x", &[]);
    assert_eq!(x.0.get("a").unwrap(), "b\"c");
    assert_eq!(x.0.get("path").unwrap(), "C:\\tmp");
    assert_eq!(x.0.get("msg").unwrap(), "line\nnext");
    let up = get(&rows, "blok_process_uptime_seconds", &[]);
    assert_eq!(up.2, Some(1_700_000_000_000));
    assert!(
        get(&rows, "rpc_latency", &[("quantile", "0.99")])
            .1
            .is_nan()
    );
    assert_eq!(get(&rows, "rpc_latency_sum", &[]).1, f64::NEG_INFINITY);
    assert_eq!(get(&rows, "rpc_latency_count", &[]).1, f64::INFINITY);
    assert_eq!(
        get(&rows, "weird_spacing", &[("a", "1"), ("b", "2")]).1,
        0.03
    );
    assert_eq!(get(&rows, "om_exemplar_total", &[]).1, 4.0);
}

#[test]
fn a_bad_line_fails_the_whole_parse_with_its_number() {
    for (body, line) in [
        ("ok 1\nbad{a=\"1\" 2\n", 2),
        ("ok 1\n\n9bad 1\n", 3),
        ("x{a=\"1\",a=\"2\"} 1", 1),
        ("x 1 notatime", 1),
        ("x abc", 1),
        ("x", 1),
        ("x{a=\"unterminated} 1", 1),
    ] {
        match parse_exposition(body) {
            Err(TsdbError::Parse { line: l, .. }) => assert_eq!(l, line, "{body}"),
            other => panic!("{body}: {other:?}"),
        }
    }
}
