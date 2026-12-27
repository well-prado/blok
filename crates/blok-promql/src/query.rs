//! Instant and range queries: the entry points a server calls.

use std::collections::BTreeMap;

use crate::Error;
use crate::ast::{Expr, ValueType};
use crate::eval::{Evaluator, Value};
use crate::model::{Labels, Series, SeriesSource};
use crate::parser::parse;

/// Prometheus' default lookback delta: an instant vector sees a sample up to 5 minutes old.
pub const DEFAULT_LOOKBACK_MS: i64 = 5 * 60 * 1000;

/// Most points a range query may return per series (Prometheus' 11,000).
pub const MAX_POINTS_PER_SERIES: i64 = 11_000;

/// One element of an instant vector result.
#[derive(Debug, Clone, PartialEq)]
pub struct VectorSample {
    /// The series' labels.
    pub labels: Labels,
    /// The evaluation time, unix ms.
    pub t_ms: i64,
    /// The value.
    pub value: f64,
}

/// What a query answers, in the Prometheus HTTP API result types.
#[derive(Debug, Clone, PartialEq)]
pub enum QueryResult {
    /// `resultType: scalar`.
    Scalar {
        /// The evaluation time, unix ms.
        t_ms: i64,
        /// The value.
        value: f64,
    },
    /// `resultType: vector`, sorted by labels.
    Vector(Vec<VectorSample>),
    /// `resultType: matrix`, sorted by labels.
    Matrix(Vec<Series>),
}

/// Query options; [`Engine::default`] is Prometheus' defaults.
#[derive(Debug, Clone, Copy)]
pub struct Engine {
    /// How far back an instant vector selector looks for a sample (left-open).
    pub lookback_ms: i64,
}

impl Default for Engine {
    fn default() -> Self {
        Self {
            lookback_ms: DEFAULT_LOOKBACK_MS,
        }
    }
}

/// [`Engine::instant_query`] with the defaults.
pub fn instant_query(
    source: &dyn SeriesSource,
    query: &str,
    t_ms: i64,
) -> Result<QueryResult, Error> {
    Engine::default().instant_query(source, query, t_ms)
}

/// [`Engine::range_query`] with the defaults.
pub fn range_query(
    source: &dyn SeriesSource,
    query: &str,
    start_ms: i64,
    end_ms: i64,
    step_ms: i64,
) -> Result<QueryResult, Error> {
    Engine::default().range_query(source, query, start_ms, end_ms, step_ms)
}

impl Engine {
    /// Evaluates `query` at `t_ms` (Prometheus `/api/v1/query`).
    pub fn instant_query(
        &self,
        source: &dyn SeriesSource,
        query: &str,
        t_ms: i64,
    ) -> Result<QueryResult, Error> {
        let expr = parse(query)?;
        self.instant(source, &expr, t_ms)
    }

    /// Evaluates a parsed expression at `t_ms`.
    pub fn instant(
        &self,
        source: &dyn SeriesSource,
        expr: &Expr,
        t_ms: i64,
    ) -> Result<QueryResult, Error> {
        let ev = Evaluator::load(source, expr, t_ms, t_ms, self.lookback_ms)?;
        Self::instant_of(&ev, expr, t_ms)
    }

    pub(crate) fn instant_of(ev: &Evaluator, expr: &Expr, t_ms: i64) -> Result<QueryResult, Error> {
        Ok(match ev.eval(expr, t_ms)? {
            Value::Scalar(value) => QueryResult::Scalar { t_ms, value },
            Value::Vector(v) => {
                let mut out: Vec<VectorSample> = v
                    .into_iter()
                    .map(|s| VectorSample {
                        labels: s.labels,
                        t_ms,
                        value: s.value,
                    })
                    .collect();
                out.sort_by(|a, b| a.labels.cmp(&b.labels));
                QueryResult::Vector(out)
            }
            Value::Matrix(m) => QueryResult::Matrix(m),
        })
    }

    /// Evaluates `query` at `start_ms`, `start_ms + step_ms`, … up to `end_ms`
    /// (Prometheus `/api/v1/query_range`).
    pub fn range_query(
        &self,
        source: &dyn SeriesSource,
        query: &str,
        start_ms: i64,
        end_ms: i64,
        step_ms: i64,
    ) -> Result<QueryResult, Error> {
        let expr = parse(query)?;
        self.range(source, &expr, start_ms, end_ms, step_ms)
    }

    /// Evaluates a parsed expression over a range.
    pub fn range(
        &self,
        source: &dyn SeriesSource,
        expr: &Expr,
        start_ms: i64,
        end_ms: i64,
        step_ms: i64,
    ) -> Result<QueryResult, Error> {
        check_range(expr, start_ms, end_ms, step_ms)?;
        let ev = Evaluator::load(source, expr, start_ms, end_ms, self.lookback_ms)?;
        Self::range_of(&ev, expr, start_ms, end_ms, step_ms)
    }

    pub(crate) fn range_of(
        ev: &Evaluator,
        expr: &Expr,
        start_ms: i64,
        end_ms: i64,
        step_ms: i64,
    ) -> Result<QueryResult, Error> {
        let mut series: BTreeMap<Labels, Vec<(i64, f64)>> = BTreeMap::new();
        let mut t = start_ms;
        while t <= end_ms {
            match ev.eval(expr, t)? {
                Value::Scalar(v) => series.entry(Labels::new()).or_default().push((t, v)),
                Value::Vector(v) => {
                    for s in v {
                        series.entry(s.labels).or_default().push((t, s.value));
                    }
                }
                Value::Matrix(_) => {
                    return Err(Error::Eval("range vector in a range query".into()));
                }
            }
            t += step_ms;
        }
        Ok(QueryResult::Matrix(
            series
                .into_iter()
                .map(|(labels, samples)| Series { labels, samples })
                .collect(),
        ))
    }
}

/// Refuses a range no answer can be given for.
pub(crate) fn check_range(
    expr: &Expr,
    start_ms: i64,
    end_ms: i64,
    step_ms: i64,
) -> Result<(), Error> {
    if step_ms <= 0 {
        return Err(Error::BadRequest(
            "zero or negative query resolution step widths are not accepted. Try a positive integer".into(),
        ));
    }
    if end_ms < start_ms {
        return Err(Error::BadRequest(
            "end timestamp must not be before start time".into(),
        ));
    }
    if (end_ms - start_ms) / step_ms + 1 > MAX_POINTS_PER_SERIES {
        return Err(Error::BadRequest(
            "exceeded maximum resolution of 11,000 points per timeseries. Try decreasing the query resolution (?step=XX)".into(),
        ));
    }
    if expr.value_type() == ValueType::Matrix {
        return Err(Error::BadRequest(
            "invalid expression type \"range vector\" for range query, must be Scalar or instant Vector".into(),
        ));
    }
    Ok(())
}
