//! BLOK-329: counts and sums by field, label and time step, checked against the lines a search
//! of the same store returns.
#![allow(clippy::unwrap_used, clippy::cast_precision_loss)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use blok_logs::{Config, Count, Counted, Error, LogLine, LogStore, Query};

const MINUTE: i64 = 60_000_000_000;
const DAY: i64 = 1_440 * MINUTE;
/// 2025-12-21T00:00:00Z
const T0: i64 = 1_766_275_200_000_000_000;
const LEVELS: [&str; 3] = ["info", "warn", "error"];

fn line(i: i64) -> LogLine {
    let mut line = LogLine {
        // Out of order, and three hours of them.
        time_ns: T0 + (i * 7_919 % 180) * MINUTE + i,
        level: LEVELS[usize::try_from(i % 7).unwrap().min(2)].into(),
        message: if i % 5 == 0 {
            "card declined"
        } else {
            "order placed"
        }
        .into(),
        app: if i % 4 == 0 { "billing" } else { "shop" }.into(),
        ..LogLine::default()
    };
    if i % 3 != 0 {
        line.add_label("user", &format!("u{}", i % 40));
        line.add_label("user2", "someone else");
    }
    let ms = if i % 11 == 0 {
        "soon".into()
    } else {
        format!("{}.5", i % 90)
    };
    line.add_label("ms", &ms);
    line
}

/// 2,000 lines over two days of ingest and several commits, so several segments and indexes.
fn store() -> (tempfile::TempDir, LogStore) {
    let dir = tempfile::tempdir().unwrap();
    let now = Arc::new(AtomicI64::new(T0));
    let mut config = Config::new(dir.path());
    let clock = Arc::clone(&now);
    config.clock = Arc::new(move || clock.load(Ordering::SeqCst));
    let store = LogStore::open(config).unwrap();
    for batch in 0..8 {
        if batch == 5 {
            now.fetch_add(DAY, Ordering::SeqCst);
        }
        let lines: Vec<LogLine> = (batch * 250..(batch + 1) * 250).map(line).collect();
        store.ingest("acme", &lines).unwrap();
        store.index_pending("acme").unwrap();
    }
    (dir, store)
}

type Value = Option<String>;

/// Lines, total and points of each value, worked out from the lines themselves.
fn by_hand(store: &LogStore, count: &Count) -> BTreeMap<Value, (u64, f64, BTreeMap<i64, f64>)> {
    let filter = Query {
        limit: 10_000,
        ..count.filter.clone()
    };
    let mut groups: BTreeMap<Value, (u64, f64, BTreeMap<i64, f64>)> = BTreeMap::new();
    for hit in store.search("acme", &filter).unwrap() {
        let read = |name: &str| match name {
            "level" => Some(hit.line.level.clone()),
            "app" => Some(hit.line.app.clone()),
            label => hit.line.labels.get(label).cloned(),
        };
        let amount = count.sum.as_deref().map_or(1.0, |name| {
            read(name).and_then(|v| v.parse().ok()).unwrap_or(0.0)
        });
        let group = groups
            .entry(count.by.as_deref().and_then(read))
            .or_default();
        group.0 += 1;
        group.1 += amount;
        if let Some(step) = count.step_ns {
            *group
                .2
                .entry(hit.line.time_ns.div_euclid(step) * step)
                .or_default() += amount;
        }
    }
    groups
}

fn check(store: &LogStore, count: &Count) -> Counted {
    let counted = store.count("acme", count).unwrap();
    let mut expected = by_hand(store, count);
    for group in &counted.groups {
        let (lines, total, mut points) = expected.remove(&group.value).unwrap();
        assert_eq!(
            (group.lines, group.total),
            (lines, total),
            "{:?} of {count:?}",
            group.value
        );
        for (at, value) in &group.points {
            assert_eq!(
                points.remove(at).unwrap_or(0.0),
                *value,
                "{at} of {count:?}"
            );
        }
        assert!(points.is_empty(), "steps left out: {points:?}");
    }
    assert_eq!(
        expected.keys().flatten().count(),
        counted.other_values,
        "{count:?}"
    );
    assert_eq!(
        expected.values().map(|g| g.0).sum::<u64>(),
        counted.other_lines,
        "{count:?}"
    );
    let sizes: Vec<u64> = counted.groups.iter().map(|g| g.lines).collect();
    assert!(sizes.is_sorted_by(|a, b| a >= b), "{sizes:?}");
    counted
}

#[test]
fn counts_and_sums_are_those_of_the_lines_a_search_finds() {
    let (_dir, store) = store();
    let filters = [
        Query::default(),
        Query {
            text: "declined".into(),
            ..Query::default()
        },
        Query {
            levels: vec!["error".into(), "warn".into()],
            app: Some("shop".into()),
            ..Query::default()
        },
        Query {
            start_ns: Some(T0 + 50 * MINUTE),
            end_ns: Some(T0 + 130 * MINUTE),
            ..Query::default()
        },
        Query {
            text: "nothing".into(),
            ..Query::default()
        },
    ];
    for filter in filters {
        for by in [
            None,
            Some("level"),
            Some("app"),
            Some("user"),
            Some("missing"),
        ] {
            for sum in [None, Some("ms")] {
                for step_ns in [None, Some(15 * MINUTE), Some(DAY)] {
                    for groups in [0, 3, 100] {
                        check(
                            &store,
                            &Count {
                                filter: filter.clone(),
                                by: by.map(Into::into),
                                sum: sum.map(Into::into),
                                step_ns,
                                groups,
                            },
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn steps_start_on_whole_multiples_and_empty_ones_are_zero() {
    let (_dir, store) = store();
    let ask = |start, end| Count {
        filter: Query {
            start_ns: Some(start),
            end_ns: Some(end),
            ..Query::default()
        },
        step_ns: Some(60 * MINUTE),
        ..Count::default()
    };
    let counted = check(&store, &ask(T0 - 90 * MINUTE, T0 + 240 * MINUTE));
    let hours: Vec<i64> = counted.groups[0]
        .points
        .iter()
        .map(|(at, _)| (at - T0) / (60 * MINUTE))
        .collect();
    assert_eq!(hours, [-2, -1, 0, 1, 2, 3]);
    let values: Vec<f64> = counted.groups[0].points.iter().map(|(_, n)| *n).collect();
    assert_eq!((values[0], values[1], values[5]), (0.0, 0.0, 0.0));
    assert_eq!(values.iter().sum::<f64>(), 2_000.0);
}

#[test]
fn a_count_that_would_answer_too_much_is_refused() {
    let (_dir, store) = store();
    let ask = |step_ns, text: &str| Count {
        filter: Query {
            text: text.into(),
            ..Query::default()
        },
        step_ns: Some(step_ns),
        ..Count::default()
    };
    for bad in [ask(1, ""), ask(0, ""), ask(-5, ""), ask(MINUTE, "nope:1")] {
        let refused = store.count("acme", &bad);
        assert!(
            matches!(refused, Err(Error::InvalidQuery(_))),
            "{bad:?}: {refused:?}"
        );
    }
    assert_eq!(
        store.count("nobody", &ask(MINUTE, "")).unwrap(),
        Counted::default()
    );
}
