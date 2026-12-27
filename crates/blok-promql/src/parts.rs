//! One query over the stores of several replicas (BLOK-456). What depends on one series alone (a
//! selector, a `rate` of one) is worked out where the series is kept, on the steps of the query;
//! the rest (aggregations, operators between vectors, `histogram_quantile`) over all of them
//! together. The numbers are those of one store that held every series, and only points travel.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::Error;
use crate::ast::{Expr, Func, Selector, ValueType};
use crate::eval::Evaluator;
use crate::json::format_value;
use crate::model::{Labels, Series, SeriesSource};
use crate::parser::parse;
use crate::query::{Engine, QueryResult, VectorSample, check_range};

/// When a query is evaluated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    /// At one time, unix ms.
    At(i64),
    /// At each step.
    Range {
        /// The first time, unix ms.
        start_ms: i64,
        /// No time after it.
        end_ms: i64,
        /// The time between two.
        step_ms: i64,
    },
}

/// What one replica knows of a query: the series of each piece that depends on one series alone,
/// in the order the query has them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Part {
    pieces: Vec<Vec<Series>>,
}

/// A series as it travels: its values one after the other from a time on, `step` apart.
#[derive(Serialize, Deserialize)]
struct Sent {
    metric: Labels,
    /// `[from, "1 2.5 NaN"]`.
    runs: Vec<(i64, String)>,
}

#[derive(Serialize, Deserialize)]
struct SentPart {
    step: i64,
    pieces: Vec<Vec<Sent>>,
}

impl When {
    fn step(self) -> i64 {
        match self {
            Self::At(_) => 1,
            Self::Range { step_ms, .. } => step_ms.max(1),
        }
    }
}

/// Whether each series of what `expr` gives comes from one series.
fn is_piece(expr: &Expr) -> bool {
    match expr {
        Expr::Selector(_) | Expr::Range { .. } => true,
        Expr::Call { func, .. } => *func != Func::HistogramQuantile,
        _ => false,
    }
}

/// Takes the pieces out of `expr` and leaves in the place of each a selector with its number.
fn take_pieces(expr: &mut Expr, pieces: &mut Vec<Expr>) {
    if is_piece(expr) {
        let stand_in = Expr::Selector(Selector {
            id: pieces.len(),
            name: None,
            matchers: Vec::new(),
            offset_ms: 0,
        });
        pieces.push(std::mem::replace(expr, stand_in));
        return;
    }
    match expr {
        Expr::Neg(inner) | Expr::Aggregate { expr: inner, .. } => take_pieces(inner, pieces),
        Expr::Binary { lhs, rhs, .. } => {
            take_pieces(lhs, pieces);
            take_pieces(rhs, pieces);
        }
        Expr::Call { args, .. } => args.iter_mut().for_each(|arg| take_pieces(arg, pieces)),
        Expr::Number(_) | Expr::Selector(_) | Expr::Range { .. } => {}
    }
}

/// The series an answer has, one point each when it is of one time.
fn series_of(result: QueryResult) -> Vec<Series> {
    match result {
        QueryResult::Scalar { .. } => Vec::new(),
        QueryResult::Matrix(series) => series,
        QueryResult::Vector(samples) => {
            let one = |s: VectorSample| Series {
                labels: s.labels,
                samples: vec![(s.t_ms, s.value)],
            };
            samples.into_iter().map(one).collect()
        }
    }
}

impl Engine {
    /// What the series of `source` give to `query`.
    pub fn part(&self, source: &dyn SeriesSource, query: &str, when: When) -> Result<Part, Error> {
        let mut expr = parse(query)?;
        checked(&expr, when)?;
        let mut taken = Vec::new();
        take_pieces(&mut expr, &mut taken);
        let pieces = taken
            .iter()
            .map(|piece| self.at(source, piece, when).map(series_of))
            .collect::<Result<_, _>>()?;
        Ok(Part { pieces })
    }

    /// The answer to `query` over every part together. A series two parts have (one that another
    /// service sent to both) is one series, with the points of the first where both have one.
    pub fn whole(&self, query: &str, when: When, parts: Vec<Part>) -> Result<QueryResult, Error> {
        let mut expr = parse(query)?;
        checked(&expr, when)?;
        let is_matrix = expr.value_type() == ValueType::Matrix;
        let mut taken = Vec::new();
        take_pieces(&mut expr, &mut taken);
        let mut data = vec![BTreeMap::<Labels, BTreeMap<i64, f64>>::new(); taken.len()];
        for part in parts {
            for (all, piece) in data.iter_mut().zip(part.pieces) {
                for series in piece {
                    let points = all.entry(series.labels).or_default();
                    for (at, value) in series.samples {
                        points.entry(at).or_insert(value);
                    }
                }
            }
        }
        let mut data = data.into_iter().map(together);
        if is_matrix {
            return Ok(QueryResult::Matrix(data.next().unwrap_or_default()));
        }
        let ev = Evaluator::given(data.collect());
        match when {
            When::At(t) => Self::instant_of(&ev, &expr, t),
            When::Range {
                start_ms,
                end_ms,
                step_ms,
            } => Self::range_of(&ev, &expr, start_ms, end_ms, step_ms),
        }
    }

    fn at(self, source: &dyn SeriesSource, expr: &Expr, when: When) -> Result<QueryResult, Error> {
        match when {
            When::At(t) => self.instant(source, expr, t),
            When::Range {
                start_ms,
                end_ms,
                step_ms,
            } => self.range(source, expr, start_ms, end_ms, step_ms),
        }
    }
}

/// Refuses a question no store can answer, before any is asked.
pub fn check(query: &str, when: When) -> Result<(), Error> {
    checked(&parse(query)?, when)
}

fn checked(expr: &Expr, when: When) -> Result<(), Error> {
    match when {
        When::At(_) => Ok(()),
        When::Range {
            start_ms,
            end_ms,
            step_ms,
        } => check_range(expr, start_ms, end_ms, step_ms),
    }
}

fn together(all: BTreeMap<Labels, BTreeMap<i64, f64>>) -> Vec<Series> {
    all.into_iter()
        .map(|(labels, points)| Series {
            labels,
            samples: points.into_iter().collect(),
        })
        .collect()
}

impl Part {
    /// The part as text, for a query of `when`.
    pub fn to_json(&self, when: When) -> String {
        let step = when.step();
        let send = |series: &Series| Sent {
            metric: series.labels.clone(),
            runs: runs(&series.samples, step),
        };
        let pieces = self.pieces.iter();
        let whole = SentPart {
            step,
            pieces: pieces.map(|p| p.iter().map(send).collect()).collect(),
        };
        serde_json::to_string(&whole).unwrap_or_default()
    }

    /// The part another replica wrote with [`Self::to_json`].
    pub fn from_json(text: &str) -> Result<Self, Error> {
        let unread = |why: String| Error::Source(format!("a replica's part cannot be read: {why}"));
        let sent: SentPart = serde_json::from_str(text).map_err(|e| unread(e.to_string()))?;
        let read = |series: Sent| -> Result<Series, Error> {
            let mut samples = Vec::new();
            for (from, values) in series.runs {
                let mut at = from;
                for value in values.split(' ') {
                    let value: f64 = value.parse().map_err(|_| unread(value.to_owned()))?;
                    samples.push((at, value));
                    at = at.saturating_add(sent.step);
                }
            }
            Ok(Series {
                labels: series.metric,
                samples,
            })
        };
        let pieces = sent.pieces.into_iter();
        let pieces = pieces
            .map(|piece| piece.into_iter().map(read).collect())
            .collect::<Result<_, _>>()?;
        Ok(Self { pieces })
    }
}

/// `samples` as stretches of values `step` apart.
fn runs(samples: &[(i64, f64)], step: i64) -> Vec<(i64, String)> {
    let mut out: Vec<(i64, String)> = Vec::new();
    let mut due = None;
    for &(at, value) in samples {
        match out.last_mut().filter(|_| due == Some(at)) {
            Some((_, values)) => {
                values.push(' ');
                values.push_str(&format_value(value));
            }
            None => out.push((at, format_value(value))),
        }
        due = at.checked_add(step);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{MemorySource, labels};

    const RANGE: When = When::Range {
        start_ms: 300_000,
        end_ms: 1_200_000,
        step_ms: 60_000,
    };
    /// One that rests on what a single replica cannot know: an average, a share, a quantile, a
    /// match between vectors, a count of series.
    const QUERIES: &[&str] = &[
        "runs_total",
        "sum(rate(runs_total[2m]))",
        "avg by (status) (increase(runs_total[5m]))",
        "sum(rate(runs_total{status=\"error\"}[2m])) / sum(rate(runs_total[2m]))",
        "histogram_quantile(0.95, sum by (le) (rate(took_bucket[5m])))",
        "count(up) - 1",
        "-max(runs_total offset 1m)",
        "runs_total > 40 and on (instance) up",
        "irate(runs_total[2m]) or absent_metric",
        "2 * 21",
    ];

    fn replica(source: &mut MemorySource, name: &str, every: u32) {
        for i in 0..=80 {
            let at = i64::from(i) * 15_000;
            // The second one started later, and stopped for a while.
            if every == 3 && (i < 20 || (40..50).contains(&i)) {
                continue;
            }
            let mut push = |metric: &str, by: (&str, &str), value: f64| {
                let series = labels([("__name__", metric), ("instance", name), by]);
                source.push(&series, at, value);
            };
            push("runs_total", ("status", "ok"), f64::from(i * every));
            push(
                "runs_total",
                ("status", "error"),
                f64::from(i / every) * 0.1,
            );
            push("up", ("job", "shop"), 1.0);
            for (n, le) in ["0.1", "1", "+Inf"].into_iter().enumerate() {
                let many = f64::from(i * every) * (f64::from(u32::try_from(n).unwrap()) + 1.0);
                push("took_bucket", ("le", le), many);
            }
        }
    }

    /// Both replicas in one store, and each in its own.
    fn stores() -> (MemorySource, Vec<MemorySource>) {
        let mut one = MemorySource::new();
        let mut each = vec![MemorySource::new(), MemorySource::new()];
        for (own, (name, every)) in each.iter_mut().zip([("a", 1), ("b", 3)]) {
            replica(&mut one, name, every);
            replica(own, name, every);
        }
        (one, each)
    }

    fn asked(each: &[MemorySource], query: &str, when: When) -> QueryResult {
        let engine = Engine::default();
        let parts = each.iter().map(|source| {
            let part = engine.part(source, query, when).unwrap();
            Part::from_json(&part.to_json(when)).unwrap()
        });
        engine.whole(query, when, parts.collect()).unwrap()
    }

    #[test]
    fn the_parts_together_are_the_answer_of_one_store() {
        let (one, each) = stores();
        let engine = Engine::default();
        for query in QUERIES {
            for when in [RANGE, When::At(900_000)] {
                let expected = engine.at(&one, &parse(query).unwrap(), when).unwrap();
                let got = asked(&each, query, when);
                assert_eq!(got.to_json(), expected.to_json(), "{query} {when:?}");
            }
        }
        let raw = "runs_total[1m]";
        let expected = engine.instant_query(&one, raw, 900_000).unwrap();
        assert_eq!(asked(&each, raw, When::At(900_000)), expected);
    }

    #[test]
    fn a_series_sent_to_two_replicas_counts_once() {
        let mut each = [MemorySource::new(), MemorySource::new()];
        let outside = labels([("__name__", "orders"), ("job", "other")]);
        for (i, source) in (0..).zip(each.iter_mut()) {
            source.push(&outside, 600_000 + i * 1000, 7.0);
        }
        let sum = asked(&each, "sum(orders)", When::At(700_000));
        assert!(sum.to_json().contains("\"7\""), "{}", sum.to_json());
    }

    #[test]
    fn what_is_not_a_number_travels_and_a_gap_stays_one() {
        let samples = vec![(0, f64::INFINITY), (10, 0.1 + 0.2), (40, f64::NEG_INFINITY)];
        let part = Part {
            pieces: vec![vec![Series {
                labels: labels([("a", "b")]),
                samples,
            }]],
        };
        let when = When::Range {
            start_ms: 0,
            end_ms: 40,
            step_ms: 10,
        };
        let text = part.to_json(when);
        assert!(text.contains("[[0,\"+Inf 0.30000000000000004\"],[40,\"-Inf\"]]"));
        assert_eq!(Part::from_json(&text).unwrap(), part);
        assert!(Part::from_json("{}").is_err());
    }

    #[test]
    fn a_query_that_is_wrong_is_refused_by_both_sides() {
        let engine = Engine::default();
        let source = MemorySource::new();
        assert!(engine.part(&source, "sum(", RANGE).is_err());
        assert!(engine.whole("sum(", RANGE, Vec::new()).is_err());
        assert!(engine.whole("up[5m]", RANGE, Vec::new()).is_err());
        let backwards = When::Range {
            start_ms: 10,
            end_ms: 0,
            step_ms: 1,
        };
        assert!(engine.whole("up", backwards, Vec::new()).is_err());
    }
}
