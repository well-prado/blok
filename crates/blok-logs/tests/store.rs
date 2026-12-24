#![allow(unknown_lints, clippy::assert_is_empty)]
//! CLOUD-14: ingest, index, search, crash recovery and limits of `blok-logs`.

#![allow(
    clippy::unwrap_used,
    clippy::too_many_lines,
    clippy::cognitive_complexity,
    clippy::format_collect,
    clippy::cast_possible_wrap
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use blok_logs::{Config, Error, Format, LimitKind, Limits, LogStore, Query};
use blok_otlp::pb::{
    Any, AnyValue, KeyValue, LogRecord, LogsRequest, Resource, ResourceLogs, ScopeLogs,
};
use prost::Message;

const DAY: i64 = 86_400_000_000_000;
/// 2025-12-21T00:00:00Z
const T0: i64 = 1_766_275_200_000_000_000;

struct Fixture {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    now: Arc<AtomicI64>,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("logs");
        Fixture {
            _dir: dir,
            root,
            now: Arc::new(AtomicI64::new(T0 + 3_600_000_000_000)),
        }
    }

    fn store(&self) -> LogStore {
        let mut config = Config::new(&self.root);
        let now = self.now.clone();
        config.clock = Arc::new(move || now.load(Ordering::SeqCst));
        config.writer_heap_bytes = 15_000_000;
        LogStore::open(config).unwrap()
    }
}

fn q(text: &str) -> Query {
    Query {
        text: text.into(),
        limit: 1000,
        ..Query::default()
    }
}

fn messages(store: &LogStore, team: &str, query: &Query) -> Vec<String> {
    store
        .search(team, query)
        .unwrap()
        .into_iter()
        .map(|h| h.line.message)
        .collect()
}

fn ndjson_body() -> String {
    [
        r#"{"tsMs":1766278800001,"level":"info","service":"shop","msg":"order placed for ana","trace_id":"AAA1","run_id":"run-1","user":"ana"}"#,
        r#"{"tsMs":1766278800002,"level":"error","service":"shop","msg":"payment failed: card declined","trace_id":"aaa1","run_id":"run-1","user":"ana"}"#,
        r#"{"timestamp":"2025-12-21T01:00:00.003Z","level":"warning","message":"slow query on orders","source":"console","replica":"shop--r1","project":"shop","environment":"prod"}"#,
        r#"{"tsMs":1766278800004,"level":"info","service":"billing","msg":"invoice sent to bob","user":"bob"}"#,
        "plain text line about orders",
    ]
    .join("\n")
}

#[test]
fn ndjson_lines_are_searchable_by_text_phrase_boolean_and_field() {
    let fx = Fixture::new();
    let store = fx.store();
    let receipt = store
        .ingest_body("acme", Format::Ndjson, ndjson_body().as_bytes())
        .unwrap();
    assert_eq!((receipt.first_seq, receipt.lines), (0, 5));
    assert!(
        store.search("acme", &q("")).unwrap().is_empty(),
        "not indexed yet"
    );
    let report = store.index_pending("acme").unwrap();
    assert_eq!((report.indexed, report.duplicates), (5, 0));

    // Newest first: the plain text line got the ingest time (01:00:00, after the others? no: 01:00 exactly).
    let all = store.search("acme", &q("")).unwrap();
    assert_eq!(all.len(), 5);
    let times: Vec<i64> = all.iter().map(|h| h.line.time_ns).collect();
    assert!(
        times.windows(2).all(|w| w[0] >= w[1]),
        "newest first: {times:?}"
    );

    assert_eq!(
        messages(&store, "acme", &q("orders")),
        vec!["slow query on orders", "plain text line about orders"]
    );
    assert_eq!(
        messages(&store, "acme", &q(r#""card declined""#)),
        vec!["payment failed: card declined"]
    );
    assert!(
        messages(&store, "acme", &q(r#""declined card""#)).is_empty(),
        "a phrase keeps its order"
    );
    assert_eq!(
        messages(&store, "acme", &q("order AND ana")),
        vec!["order placed for ana"]
    );
    assert_eq!(
        messages(&store, "acme", &q("ana bob")).len(),
        0,
        "bare terms are ANDed"
    );
    assert_eq!(messages(&store, "acme", &q("ana OR bob")).len(), 2);
    assert_eq!(
        messages(&store, "acme", &q("ana AND NOT payment")),
        vec!["order placed for ana"]
    );
    assert_eq!(
        messages(&store, "acme", &q("(ana OR bob) AND NOT invoice")),
        vec!["order placed for ana"]
    );
    assert_eq!(
        messages(&store, "acme", &q("orders -slow")),
        vec!["plain text line about orders"]
    );
    assert_eq!(
        messages(&store, "acme", &q("level:error")),
        vec!["payment failed: card declined"]
    );
    assert_eq!(
        messages(&store, "acme", &q("app:billing")),
        vec!["invoice sent to bob"]
    );
    assert_eq!(
        messages(&store, "acme", &q(r#"label:"user=bob""#)),
        vec!["invoice sent to bob"]
    );
    assert_eq!(
        messages(&store, "acme", &q("environment:prod AND slow")),
        vec!["slow query on orders"]
    );
    assert!(matches!(
        store.search("acme", &q("time:[0 TO 1]")),
        Err(Error::InvalidQuery(_))
    ));
    assert!(matches!(
        store.search("acme", &q("(unclosed")),
        Err(Error::InvalidQuery(_))
    ));
}

#[test]
fn structured_filters_and_limit() {
    let fx = Fixture::new();
    let store = fx.store();
    store
        .ingest_body("acme", Format::Ndjson, ndjson_body().as_bytes())
        .unwrap();
    store.index_pending("acme").unwrap();
    let by = |query: Query| messages(&store, "acme", &query);
    let base = Query {
        limit: 1000,
        ..Query::default()
    };
    assert_eq!(
        by(Query {
            trace_id: Some("AAA1".into()),
            ..base.clone()
        })
        .len(),
        2
    );
    assert_eq!(
        by(Query {
            run_id: Some("run-1".into()),
            levels: vec!["ERROR".into()],
            ..base.clone()
        }),
        vec!["payment failed: card declined"]
    );
    assert_eq!(
        by(Query {
            levels: vec!["warn".into(), "error".into()],
            ..base.clone()
        })
        .len(),
        2
    );
    assert_eq!(
        by(Query {
            replica: Some("shop--r1".into()),
            source: Some("console".into()),
            ..base.clone()
        })
        .len(),
        1
    );
    assert_eq!(
        by(Query {
            labels: vec![("user".into(), "ana".into())],
            ..base.clone()
        })
        .len(),
        2
    );
    assert_eq!(
        by(Query {
            app: Some("shop".into()),
            ..base.clone()
        })
        .len(),
        3
    );
    let two = by(Query {
        limit: 2,
        ..base.clone()
    });
    assert_eq!(two.len(), 2);
}

#[test]
fn time_range_is_start_inclusive_end_exclusive_and_spans_days() {
    let fx = Fixture::new();
    let store = fx.store();
    for day in 0..3 {
        fx.now.store(T0 + day * DAY + 1000, Ordering::SeqCst);
        let lines: String = (0..10)
            .map(|i| {
                format!(
                    "{{\"tsMs\":{},\"level\":\"info\",\"msg\":\"day {day} line {i}\"}}\n",
                    (T0 + day * DAY) / 1_000_000 + i
                )
            })
            .collect();
        store
            .ingest_body("acme", Format::Ndjson, lines.as_bytes())
            .unwrap();
        store.index_pending("acme").unwrap();
    }
    assert_eq!(store.days("acme").unwrap().len(), 3);
    let range = |start: i64, end: i64| Query {
        start_ns: Some(start),
        end_ns: Some(end),
        limit: 1000,
        ..Query::default()
    };
    assert_eq!(messages(&store, "acme", &range(T0, T0 + DAY)).len(), 10);
    let edge = messages(&store, "acme", &range(T0 + 5_000_000, T0 + DAY + 2_000_000));
    assert_eq!(edge.len(), 7, "{edge:?}");
    assert_eq!(edge[0], "day 1 line 1");
    assert_eq!(edge[6], "day 0 line 5");
    let newest = messages(
        &store,
        "acme",
        &Query {
            limit: 3,
            ..Query::default()
        },
    );
    assert_eq!(newest, vec!["day 2 line 9", "day 2 line 8", "day 2 line 7"]);
}

fn otlp_json() -> String {
    serde_json::json!({
        "resourceLogs": [{
            "resource": { "attributes": [
                { "key": "service.name", "value": { "stringValue": "checkout" } },
                { "key": "deployment.environment", "value": { "stringValue": "staging" } },
                { "key": "service.instance.id", "value": { "stringValue": "pod-7" } }
            ]},
            "scopeLogs": [{ "logRecords": [
                {
                    "timeUnixNano": "1766278800000000000",
                    "severityText": "ERROR",
                    "body": { "stringValue": "upstream timed out" },
                    "traceId": "5B8EFFF798038103D269B633813FC60C",
                    "spanId": "EEE19B7EC3C1B174",
                    "attributes": [
                        { "key": "http.status_code", "value": { "intValue": "504" } },
                        { "key": "blok.run_id", "value": { "stringValue": "run-9" } }
                    ]
                },
                { "observedTimeUnixNano": "1766278801000000000", "severityNumber": 9, "body": { "stringValue": "retry ok" } }
            ]}]
        }]
    })
    .to_string()
}

#[test]
fn otlp_json_logs_map_resource_and_attributes() {
    let fx = Fixture::new();
    let store = fx.store();
    store
        .ingest_body("acme", Format::OtlpJson, otlp_json().as_bytes())
        .unwrap();
    store.index_pending("acme").unwrap();
    let hits = store.search("acme", &q("app:checkout")).unwrap();
    assert_eq!(hits.len(), 2);
    let first = &hits[1].line;
    assert_eq!(first.message, "upstream timed out");
    assert_eq!(first.level, "error");
    assert_eq!(
        (first.environment.as_str(), first.replica.as_str()),
        ("staging", "pod-7")
    );
    assert_eq!(first.trace_id, "5b8efff798038103d269b633813fc60c");
    assert_eq!(first.run_id, "run-9");
    assert_eq!(hits[0].line.level, "info");
    assert_eq!(
        messages(&store, "acme", &q(r#"label:"http.status_code=504""#)),
        vec!["upstream timed out"]
    );
    let by_trace = Query {
        trace_id: Some("5B8EFFF798038103D269B633813FC60C".into()),
        ..Query::default()
    };
    assert_eq!(
        messages(&store, "acme", &by_trace),
        vec!["upstream timed out"]
    );
}

fn kv(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.into(),
        value: Some(AnyValue {
            value: Some(Any::StringValue(value.into())),
        }),
    }
}

#[test]
fn otlp_protobuf_logs_are_ingested() {
    let fx = Fixture::new();
    let store = fx.store();
    let request = LogsRequest {
        resource_logs: vec![ResourceLogs {
            resource: Some(Resource {
                attributes: vec![kv("service.name", "worker")],
                ..Resource::default()
            }),
            scope_logs: vec![ScopeLogs {
                log_records: vec![LogRecord {
                    time_unix_nano: 1_766_278_800_000_000_000,
                    severity_number: 17,
                    body: Some(AnyValue {
                        value: Some(Any::StringValue("job crashed".into())),
                    }),
                    attributes: vec![kv("queue", "emails")],
                    trace_id: vec![0xab; 16],
                    ..LogRecord::default()
                }],
                ..ScopeLogs::default()
            }],
            ..ResourceLogs::default()
        }],
    };
    store
        .ingest_body("acme", Format::OtlpProtobuf, &request.encode_to_vec())
        .unwrap();
    store.index_pending("acme").unwrap();
    let hits = store
        .search("acme", &q("crashed AND app:worker AND level:error"))
        .unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].line.trace_id, "ab".repeat(16));
    assert_eq!(
        hits[0].line.labels.get("queue").map(String::as_str),
        Some("emails")
    );
    assert!(matches!(
        store.ingest_body("acme", Format::OtlpProtobuf, b"\xff\xff\xff"),
        Err(Error::InvalidBody(_))
    ));
}

#[test]
fn a_query_never_reads_another_team() {
    let fx = Fixture::new();
    let store = fx.store();
    store
        .ingest_body(
            "team-a",
            Format::Ndjson,
            b"{\"msg\":\"secret of a\",\"team\":\"team-a\"}\n",
        )
        .unwrap();
    store
        .ingest_body(
            "team-b",
            Format::Ndjson,
            b"{\"msg\":\"secret of b\",\"team\":\"team-b\"}\n",
        )
        .unwrap();
    store.index_all_pending().unwrap();
    assert_eq!(
        messages(&store, "team-a", &q("secret")),
        vec!["secret of a"]
    );
    assert_eq!(
        messages(&store, "team-b", &q("secret")),
        vec!["secret of b"]
    );
    assert!(messages(&store, "team-a", &q(r#"label:"team=team-b""#)).is_empty());
    assert!(
        messages(&store, "team-a", &q("secret OR b"))
            .iter()
            .all(|m| m == "secret of a")
    );
    assert!(matches!(
        store.search("team-a", &q("team:team-b")),
        Err(Error::InvalidQuery(_))
    ));
    for bad in ["../team-b", "team-a/../team-b", "", ".hidden", "a b"] {
        assert!(
            matches!(store.search(bad, &q("secret")), Err(Error::InvalidTeam(_))),
            "{bad}"
        );
        assert!(
            matches!(store.ingest(bad, &[]), Err(Error::InvalidTeam(_))),
            "{bad}"
        );
    }
    assert!(store.search("team-c", &q("secret")).unwrap().is_empty());
    assert!(!fx.root.join("team-c").exists(), "a search creates nothing");
}

fn numbered(from: usize, to: usize) -> String {
    (from..to)
        .map(|i| {
            format!(
                "{{\"tsMs\":{},\"msg\":\"line n{i}\"}}\n",
                T0 / 1_000_000 + i as i64
            )
        })
        .collect()
}

fn count(store: &LogStore, team: &str) -> Vec<u64> {
    let mut seqs: Vec<u64> = store
        .search(
            team,
            &Query {
                limit: 10_000,
                ..Query::default()
            },
        )
        .unwrap()
        .into_iter()
        .map(|h| h.seq)
        .collect();
    seqs.sort_unstable();
    seqs
}

#[test]
fn a_crash_loses_no_acknowledged_line_and_duplicates_none() {
    let fx = Fixture::new();
    {
        let store = fx.store();
        store
            .ingest_body("acme", Format::Ndjson, numbered(0, 100).as_bytes())
            .unwrap();
        store.index_pending("acme").unwrap();
        store
            .ingest_body("acme", Format::Ndjson, numbered(100, 250).as_bytes())
            .unwrap();
        // Crash: acknowledged, never indexed.
    }
    let cursor = fx.root.join("acme/cursor.json");
    let before = std::fs::read(&cursor).unwrap();
    {
        let store = fx.store();
        let report = store.index_pending("acme").unwrap();
        assert_eq!((report.indexed, report.duplicates), (150, 0));
        assert_eq!(count(&store, "acme"), (0..250).collect::<Vec<u64>>());
    }
    // Crash after the index committed but before the cursor moved: the lines are read again.
    std::fs::write(&cursor, &before).unwrap();
    // And a torn, unacknowledged tail on the raw segment.
    let segment = std::fs::read_dir(fx.root.join("acme/raw"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let mut torn = std::fs::read(&segment).unwrap();
    torn.extend_from_slice(b"{\"seq\":250,\"at\":1,\"li");
    std::fs::write(&segment, torn).unwrap();
    let store = fx.store();
    let report = store.index_pending("acme").unwrap();
    assert_eq!((report.indexed, report.duplicates), (0, 150));
    assert_eq!(count(&store, "acme"), (0..250).collect::<Vec<u64>>());
    let next = store
        .ingest_body("acme", Format::Ndjson, numbered(250, 260).as_bytes())
        .unwrap();
    assert_eq!(
        next.first_seq, 250,
        "sequence numbers continue after the torn tail"
    );
    store.index_pending("acme").unwrap();
    assert_eq!(count(&store, "acme"), (0..260).collect::<Vec<u64>>());
    assert_eq!(messages(&store, "acme", &q("n255")), vec!["line n255"]);
}

#[test]
fn raw_segments_rotate_and_indexed_ones_are_deleted() {
    let fx = Fixture::new();
    let mut config = Config::new(&fx.root);
    config.segment_bytes = 2_000;
    config.index_batch_bytes = 3_000;
    config.writer_heap_bytes = 15_000_000;
    let now = fx.now.clone();
    config.clock = Arc::new(move || now.load(Ordering::SeqCst));
    let store = LogStore::open(config).unwrap();
    for chunk in 0..20 {
        store
            .ingest_body(
                "acme",
                Format::Ndjson,
                numbered(chunk * 10, chunk * 10 + 10).as_bytes(),
            )
            .unwrap();
    }
    assert!(std::fs::read_dir(fx.root.join("acme/raw")).unwrap().count() > 5);
    let report = store.index_pending("acme").unwrap();
    assert_eq!(report.indexed, 200);
    assert_eq!(
        std::fs::read_dir(fx.root.join("acme/raw")).unwrap().count(),
        1,
        "only the active segment stays"
    );
    assert_eq!(count(&store, "acme"), (0..200).collect::<Vec<u64>>());
}

fn fill_days(fx: &Fixture, store: &LogStore, days: i64) {
    for day in 0..days {
        fx.now.store(T0 + day * DAY + 1000, Ordering::SeqCst);
        store
            .ingest_body("acme", Format::Ndjson, numbered(0, 200).as_bytes())
            .unwrap();
        store.index_pending("acme").unwrap();
    }
}

#[test]
fn retention_deletes_old_days_and_records_the_event() {
    let fx = Fixture::new();
    let store = fx.store();
    fill_days(&fx, &store, 3);
    store
        .set_limits(
            "acme",
            Limits {
                retention_days: 1,
                disk_cap_bytes: u64::MAX,
            },
        )
        .unwrap();
    let events = store.enforce_limits("acme").unwrap();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(
        (events[0].kind, events[0].day.as_str()),
        (LimitKind::Retention, "2025-12-21")
    );
    assert!(events[0].bytes > 0);
    let days: Vec<String> = store
        .days("acme")
        .unwrap()
        .into_iter()
        .map(|d| d.day)
        .collect();
    assert_eq!(days, vec!["2025-12-22", "2025-12-23"]);
    store.index_pending("acme").unwrap();
    let recorded = messages(
        &store,
        "acme",
        &q("app:blok-logs AND label:\"event=retention\""),
    );
    assert_eq!(recorded.len(), 1, "the event is in the team's own logs");
    assert!(store.enforce_limits("acme").unwrap().is_empty());
}

#[test]
fn the_disk_cap_deletes_the_oldest_closed_day_first_then_refuses_ingest() {
    let fx = Fixture::new();
    let store = fx.store();
    fill_days(&fx, &store, 3);
    let used = store.disk_usage("acme").unwrap();
    store
        .set_limits(
            "acme",
            Limits {
                retention_days: 30,
                disk_cap_bytes: used - 1,
            },
        )
        .unwrap();
    let events = store.enforce_limits("acme").unwrap();
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(
        (events[0].kind, events[0].day.as_str()),
        (LimitKind::DiskCap, "2025-12-21")
    );
    assert!(store.disk_usage("acme").unwrap() < used);

    store
        .set_limits(
            "acme",
            Limits {
                retention_days: 30,
                disk_cap_bytes: 1,
            },
        )
        .unwrap();
    let events = store.enforce_limits("acme").unwrap();
    let kinds: Vec<(LimitKind, String)> = events.iter().map(|e| (e.kind, e.day.clone())).collect();
    assert_eq!(
        kinds,
        vec![
            (LimitKind::DiskCap, "2025-12-22".into()),
            (LimitKind::OverCap, String::new())
        ]
    );
    assert_eq!(store.days("acme").unwrap().len(), 1, "today's index stays");
    assert!(matches!(
        store.ingest_body("acme", Format::Ndjson, b"x\n"),
        Err(Error::OverDiskCap { .. })
    ));

    store
        .set_limits(
            "acme",
            Limits {
                retention_days: 30,
                disk_cap_bytes: u64::MAX,
            },
        )
        .unwrap();
    assert!(store.enforce_limits("acme").unwrap().is_empty());
    store
        .ingest_body("acme", Format::Ndjson, b"back under the cap\n")
        .unwrap();
    store.index_pending("acme").unwrap();
    assert_eq!(
        messages(&store, "acme", &q(r#""under the cap""#)),
        vec!["back under the cap"]
    );
    assert_eq!(
        messages(&store, "acme", &q(r#"label:"event=disk_cap""#)).len(),
        2
    );
    assert_eq!(
        messages(&store, "acme", &q(r#"label:"event=over_cap""#)).len(),
        1
    );
}

#[test]
fn reopened_store_finds_closed_days() {
    let fx = Fixture::new();
    {
        let store = fx.store();
        fill_days(&fx, &store, 2);
    }
    let store = fx.store();
    assert_eq!(count(&store, "acme").len(), 400);
    let days = store.days("acme").unwrap();
    assert!(days[0].closed && !days[1].closed);
    assert_eq!(days[0].meta.lines, 200);
}
