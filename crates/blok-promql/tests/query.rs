#![allow(unknown_lints, clippy::assert_is_empty)]
//! Parser, functions, aggregations, arithmetic, staleness and JSON of blok-promql on small series
//! whose answers are worked out by hand.
#![allow(clippy::float_cmp, clippy::unwrap_used, clippy::panic)]

use blok_promql::{
    Engine, Error, Labels, MemorySource, QueryResult, Series, error_json, instant_query, labels,
    parse, range_query, stale_nan,
};

const S: i64 = 1000;

type Spec<'a> = (&'a [(&'a str, &'a str)], &'a [(i64, f64)]);

fn src(series: &[Spec<'_>]) -> MemorySource {
    let mut m = MemorySource::new();
    for (l, samples) in series {
        m.add(Series {
            labels: labels(l.iter().copied()),
            samples: samples.to_vec(),
        });
    }
    m
}

fn vector(r: QueryResult) -> Vec<(Labels, f64)> {
    match r {
        QueryResult::Vector(v) => v.into_iter().map(|s| (s.labels, s.value)).collect(),
        other => panic!("expected a vector, got {other:?}"),
    }
}

fn one(r: QueryResult) -> f64 {
    let v = vector(r);
    assert_eq!(v.len(), 1, "{v:?}");
    v[0].1
}

/// A counter sampled every 15 s: 0, 10, 20, …
fn counter() -> MemorySource {
    let samples: Vec<(i64, f64)> = (0..=40)
        .map(|i| (i * 15 * S, f64::from(i32::try_from(i * 10).unwrap())))
        .collect();
    src(&[(&[("__name__", "c_total"), ("job", "a")], &samples)])
}

#[test]
fn parses_the_subset() {
    for q in [
        "up",
        r#"c_total{job="a",status=~"2..|3..",x!="y",z!~"q"}"#,
        r#"{__name__="up"}"#,
        "rate(c_total[5m])",
        "rate(c_total[1h30m] offset 5m)",
        "c_total offset -1m",
        "sum by (job) (rate(c_total[5m]))",
        "sum(rate(c_total[5m])) without (instance)",
        "avg(up) + min(up) - max(up) * count(up) / 2 % 3",
        "histogram_quantile(0.9, sum by (le) (rate(h_bucket[5m])))",
        "-up",
        "(1 + 2) * 3",
        "up > bool 1",
        "a + on(job) b",
        "a / ignoring(code) b",
        "irate(c[1m]) + idelta(g[1m]) + delta(g[1m]) + increase(c[1m])",
        "1e3 + 0x10 + Inf - NaN",
        "up # a comment",
        "a > 1 and on(job) b or c unless d",
    ] {
        parse(q).unwrap_or_else(|e| panic!("{q}: {e}"));
    }
}

#[test]
fn refuses_what_it_cannot_answer_exactly() {
    for q in [
        "topk(3, up)",
        "quantile(0.9, up)",
        "stddev(up)",
        "label_replace(up, \"a\", \"b\", \"c\", \"d\")",
        "abs(up)",
        "up ^ 2",
        "up atan2 up",
        "rate(c[5m:1m])",
        "max_over_time(rate(c[5m])[1h:])",
        "(up)[1h:5m]",
        "up @ 100",
        "a * on(job) group_left b",
        "\"text\"",
        r#"{"quoted.name"}"#,
    ] {
        match parse(q) {
            Err(e @ Error::Unsupported(_)) => {
                assert_eq!(e.error_type(), "unsupported_query");
                assert_eq!(e.http_status(), 422);
            }
            other => panic!("{q}: expected unsupported, got {other:?}"),
        }
    }
}

#[test]
fn refuses_invalid_queries() {
    for q in [
        "",
        "sum(",
        "rate(up)",
        "up[5m] + 1",
        "1 > 2",
        "up and 1",
        "up and bool up",
        "up + bool 1",
        "1 + on(a) up",
        r#"{job=""}"#,
        r#"{job=~".*"}"#,
        r#"up{__name__="x"}"#,
        "up[5]",
        "up offset 5m offset 1m",
        "(up) offset 5m",
        "(up)[5m]",
        "histogram_quantile(up, up)",
        "sum(up, up)",
        "sum by (a) (up) by (b)",
        r#"up{a=~"("}"#,
        "up{a=b}",
        "5 up",
    ] {
        match parse(q) {
            Err(e @ Error::Parse(_)) => assert_eq!(e.http_status(), 400),
            other => panic!("{q}: expected a parse error, got {other:?}"),
        }
    }
}

#[test]
fn rate_and_increase_extrapolate_like_prometheus() {
    let s = counter();
    // 5m at t=600s: samples in (300s, 600s] are 21..40 (19 intervals of 15 s, 285 s, +190).
    // Start is 15 s away (< 1.1 × 15 s): extrapolated to the boundary; the end is the last sample.
    // increase = 190 × 300 / 285 = 200, rate = 200 / 300.
    assert!(
        (one(instant_query(&s, "increase(c_total[5m])", 600 * S).unwrap()) - 200.0).abs() < 1e-12
    );
    assert!(
        (one(instant_query(&s, "rate(c_total[5m])", 600 * S).unwrap()) - 200.0 / 300.0).abs()
            < 1e-12
    );
    // irate: last two samples, 10 per 15 s.
    assert!(
        (one(instant_query(&s, "irate(c_total[5m])", 600 * S).unwrap()) - 10.0 / 15.0).abs()
            < 1e-12
    );
    // A single sample in the range: no result.
    assert!(vector(instant_query(&s, "rate(c_total[10s])", 600 * S).unwrap()).is_empty());
}

#[test]
fn rate_handles_counter_resets_and_the_zero_floor() {
    // 100, 110, 5 (reset), 15: increase 10 + 5 + 10 = 25 over 45 s.
    let s = src(&[(
        &[("__name__", "c")],
        &[
            (15 * S, 100.0),
            (30 * S, 110.0),
            (45 * S, 5.0),
            (60 * S, 15.0),
        ],
    )]);
    let inc = one(instant_query(&s, "increase(c[1m])", 60 * S).unwrap());
    // Window (0, 60]: 15 s to the start, extrapolated (< 16.5 s): 25 × 60 / 45.
    assert!((inc - 25.0 * 60.0 / 45.0).abs() < 1e-12, "{inc}");
    let irate = one(instant_query(&s, "irate(c[1m])", 60 * S).unwrap());
    assert!((irate - 10.0 / 15.0).abs() < 1e-12);
    // A young counter: 1, 4, 7 at 15/30/45 s; zero is 5 s before the first sample, which is closer
    // than the 15 s to the window's start, so the extrapolation stops there: 6 × 35 / 30.
    let y = src(&[(
        &[("__name__", "c")],
        &[(15 * S, 1.0), (30 * S, 4.0), (45 * S, 7.0)],
    )]);
    let inc = one(instant_query(&y, "increase(c[45s])", 45 * S).unwrap());
    assert!((inc - 6.0 * 35.0 / 30.0).abs() < 1e-12, "{inc}");
}

#[test]
fn delta_and_idelta_are_for_gauges() {
    let s = src(&[(
        &[("__name__", "g")],
        &[(15 * S, 10.0), (30 * S, 4.0), (45 * S, 7.0), (60 * S, 1.0)],
    )]);
    let d = one(instant_query(&s, "delta(g[1m])", 60 * S).unwrap());
    assert!((d - (-9.0 * 60.0 / 45.0)).abs() < 1e-12, "{d}");
    assert_eq!(
        one(instant_query(&s, "idelta(g[1m])", 60 * S).unwrap()),
        -6.0
    );
}

#[test]
fn instant_vectors_honor_lookback_and_staleness() {
    let s = src(&[
        (&[("__name__", "g"), ("i", "a")], &[(0, 1.0), (60 * S, 2.0)]),
        (
            &[("__name__", "g"), ("i", "b")],
            &[(0, 1.0), (60 * S, 2.0), (90 * S, stale_nan())],
        ),
    ]);
    let at = |t| vector(instant_query(&s, "g", t).unwrap());
    assert_eq!(at(80 * S).len(), 2);
    // After the staleness marker b is gone at once; a stays for 5 minutes (left-open).
    assert_eq!(at(90 * S).len(), 1);
    assert_eq!(at(359_999).len(), 1);
    assert_eq!(at(360 * S).len(), 0);
    // A shorter lookback.
    let e = Engine {
        lookback_ms: 10 * S,
    };
    assert_eq!(vector(e.instant_query(&s, "g", 80 * S).unwrap()).len(), 0);
    // Range selectors skip the marker.
    let QueryResult::Matrix(m) = instant_query(&s, "g[5m]", 100 * S).unwrap() else {
        panic!()
    };
    assert!(m.iter().all(|s| s.samples.iter().all(|(_, v)| !v.is_nan())));
}

#[test]
fn offset_shifts_the_evaluation() {
    let s = counter();
    assert_eq!(
        one(instant_query(&s, "c_total offset 1m", 600 * S).unwrap()),
        360.0
    );
    let a = one(instant_query(&s, "rate(c_total[5m] offset 1m)", 600 * S).unwrap());
    let b = one(instant_query(&s, "rate(c_total[5m])", 540 * S).unwrap());
    assert_eq!(a, b);
}

#[test]
fn aggregations_group_and_drop_the_name() {
    let s = src(&[
        (&[("__name__", "m"), ("svc", "a"), ("i", "1")], &[(0, 1.0)]),
        (&[("__name__", "m"), ("svc", "a"), ("i", "2")], &[(0, 3.0)]),
        (&[("__name__", "m"), ("svc", "b"), ("i", "1")], &[(0, 10.0)]),
    ]);
    let q = |e: &str| vector(instant_query(&s, e, 0).unwrap());
    assert_eq!(q("sum(m)"), vec![(Labels::new(), 14.0)]);
    assert_eq!(
        q("sum by (svc) (m)"),
        vec![
            (labels([("svc", "a")]), 4.0),
            (labels([("svc", "b")]), 10.0)
        ]
    );
    assert_eq!(q("avg(m) by (svc)")[0].1, 2.0);
    assert_eq!(q("max without (i) (m)")[0], (labels([("svc", "a")]), 3.0));
    assert_eq!(q("min(m)")[0].1, 1.0);
    assert_eq!(
        q("count by (i) (m)"),
        vec![(labels([("i", "1")]), 2.0), (labels([("i", "2")]), 1.0)]
    );
    assert!(q("sum(nothing)").is_empty());
}

#[test]
fn arithmetic_and_comparisons() {
    let s = src(&[
        (&[("__name__", "a"), ("j", "x")], &[(0, 6.0)]),
        (&[("__name__", "a"), ("j", "y")], &[(0, 2.0)]),
        (&[("__name__", "b"), ("j", "x")], &[(0, 3.0)]),
        (&[("__name__", "b"), ("j", "z")], &[(0, 3.0)]),
    ]);
    let q = |e: &str| vector(instant_query(&s, e, 0).unwrap());
    assert_eq!(
        q("a * 2"),
        vec![(labels([("j", "x")]), 12.0), (labels([("j", "y")]), 4.0)]
    );
    assert_eq!(q("12 / a")[0].1, 2.0);
    assert_eq!(q("a / b"), vec![(labels([("j", "x")]), 2.0)]);
    assert_eq!(q("-a")[0], (labels([("j", "x")]), -6.0));
    // A filter keeps the name and the vector's value, whichever side the scalar is on.
    assert_eq!(
        q("a > 3"),
        vec![(labels([("__name__", "a"), ("j", "x")]), 6.0)]
    );
    assert_eq!(
        q("3 < a"),
        vec![(labels([("__name__", "a"), ("j", "x")]), 6.0)]
    );
    assert_eq!(
        q("a > bool 3"),
        vec![(labels([("j", "x")]), 1.0), (labels([("j", "y")]), 0.0)]
    );
    assert_eq!(
        q("a >= b"),
        vec![(labels([("__name__", "a"), ("j", "x")]), 6.0)]
    );
    assert_eq!(q("sum(a) - on() sum(b)"), vec![(Labels::new(), 2.0)]);
    assert_eq!(q("a + on(j) b"), vec![(labels([("j", "x")]), 9.0)]);
    match instant_query(&s, "1 + 2 * 3 - 4 / 2", 0).unwrap() {
        QueryResult::Scalar { value, .. } => assert_eq!(value, 5.0),
        other => panic!("{other:?}"),
    }
}

#[test]
fn matching_errors_and_duplicate_label_sets() {
    let s = src(&[
        (&[("__name__", "a"), ("j", "x")], &[(0, 1.0)]),
        (&[("__name__", "b"), ("j", "x")], &[(0, 1.0)]),
    ]);
    // Two series that differ only by name collide once rate/arithmetic drop it.
    let e = instant_query(&s, r#"{__name__=~"a|b"} * 2"#, 0).unwrap_err();
    assert_eq!(e.error_type(), "execution");
    let e = instant_query(&s, r#"a + ignoring(j) {__name__=~"a|b"}"#, 0).unwrap_err();
    assert!(e.message().contains("many-to-many"), "{e}");
    let e = instant_query(&s, r#"{__name__=~"a|b"} + ignoring(j) sum(a)"#, 0).unwrap_err();
    assert!(e.message().contains("group_left"), "{e}");
}

#[test]
fn histogram_quantile_over_classic_buckets() {
    fn b(le: &'static str, v: f64) -> (Vec<(&'static str, &'static str)>, f64) {
        (vec![("__name__", "h_bucket"), ("s", "x"), ("le", le)], v)
    }
    let rows = [b("1", 2.0), b("2", 6.0), b("+Inf", 10.0), b("oops", 99.0)];
    let mut m = MemorySource::new();
    for (l, v) in &rows {
        m.push(&labels(l.iter().copied()), 0, *v);
    }
    let q = |e: &str| vector(instant_query(&m, e, 0).unwrap());
    assert_eq!(
        q("histogram_quantile(0.5, h_bucket)"),
        vec![(labels([("s", "x")]), 1.75)]
    );
    assert_eq!(q("histogram_quantile(0.1, h_bucket)")[0].1, 0.5);
    assert_eq!(q("histogram_quantile(1, h_bucket)")[0].1, 2.0);
    assert_eq!(q("histogram_quantile(2, h_bucket)")[0].1, f64::INFINITY);
    assert!(
        q("histogram_quantile(0.5, h_bucket{le!=\"+Inf\"})")[0]
            .1
            .is_nan()
    );
}

#[test]
fn range_queries_step_through_time() {
    let s = counter();
    let QueryResult::Matrix(m) =
        range_query(&s, "rate(c_total[1m])", 60 * S, 120 * S, 30 * S).unwrap()
    else {
        panic!()
    };
    assert_eq!(m.len(), 1);
    assert_eq!(m[0].labels, labels([("job", "a")]));
    assert_eq!(
        m[0].samples.iter().map(|p| p.0).collect::<Vec<_>>(),
        vec![60 * S, 90 * S, 120 * S]
    );
    let QueryResult::Matrix(m) = range_query(&s, "1 + 1", 0, 60 * S, 60 * S).unwrap() else {
        panic!()
    };
    assert_eq!(m[0].samples, vec![(0, 2.0), (60 * S, 2.0)]);
    assert_eq!(
        range_query(&s, "c_total", 0, 1, 0)
            .unwrap_err()
            .http_status(),
        400
    );
    assert_eq!(
        range_query(&s, "c_total[1m]", 0, 1, 1)
            .unwrap_err()
            .http_status(),
        400
    );
    assert_eq!(
        range_query(&s, "c_total", 0, 11_000, 1)
            .unwrap_err()
            .http_status(),
        400
    );
}

#[test]
fn answers_in_prometheus_json() {
    let s = counter();
    let r = instant_query(&s, "c_total", 600 * S + 500).unwrap();
    assert_eq!(
        r.to_json(),
        r#"{"status":"success","data":{"resultType":"vector","result":[{"metric":{"__name__":"c_total","job":"a"},"value":[600.500,"400"]}]}}"#
    );
    assert_eq!(r.to_json_value()["data"]["result"][0]["value"][1], "400");
    let r = range_query(&s, "sum(c_total)", 0, 30 * S, 15 * S).unwrap();
    assert_eq!(
        r.data_json(),
        r#"{"resultType":"matrix","result":[{"metric":{},"values":[[0,"0"],[15,"10"],[30,"20"]]}]}"#
    );
    let r = instant_query(&s, "1/0", 0).unwrap();
    assert_eq!(
        r.data_json(),
        r#"{"resultType":"scalar","result":[0,"+Inf"]}"#
    );
    assert_eq!(
        error_json(&parse("topk(1, up)").unwrap_err()),
        r#"{"status":"error","errorType":"unsupported_query","error":"the `topk` aggregation is not supported by BLOK's PromQL subset"}"#
    );
}
