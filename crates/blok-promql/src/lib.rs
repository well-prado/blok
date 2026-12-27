//! BLOK's PromQL: a subset of the Prometheus query language evaluated with Prometheus 3 semantics
//! over any [`SeriesSource`], the Prometheus HTTP API JSON shapes, and the text exposition parser
//! used to scrape other services (ADR 0047, CLOUD-11).
//!
//! ```
//! use blok_promql::{MemorySource, instant_query, labels};
//!
//! let mut src = MemorySource::new();
//! let l = labels([("__name__", "blok_workflow_runs_total"), ("workflow", "pay")]);
//! for i in 0..=20 {
//!     src.push(&l, i * 15_000, (i * 3) as f64);
//! }
//! let r = instant_query(&src, "sum by (workflow) (rate(blok_workflow_runs_total[1m]))", 300_000).unwrap();
//! assert_eq!(r.result_type(), "vector");
//! assert!(r.to_json().starts_with(r#"{"status":"success","data":{"resultType":"vector""#));
//! ```
//!
//! Anything valid in PromQL but outside the subset is [`Error::Unsupported`], which a server answers
//! with 422 `unsupported_query`: never a number computed differently from Prometheus.

// Parity with Prometheus means exact float comparisons, as its Go code does.
#![allow(clippy::float_cmp)]

pub mod ast;
mod error;
mod eval;
mod json;
mod lexer;
mod model;
mod parser;
mod parts;
mod quantile;
mod query;
pub mod scrape;

pub use error::Error;
pub use json::{error_json, format_timestamp, format_value};
pub use lexer::parse_duration;
pub use model::{
    Labels, METRIC_NAME, MatchOp, Matcher, MemorySource, STALE_NAN_BITS, Series, SeriesSource,
    is_stale, labels, stale_nan,
};
pub use parser::parse;
pub use parts::{Part, When, check};
pub use quantile::{Bucket, bucket_quantile};
pub use query::{
    DEFAULT_LOOKBACK_MS, Engine, MAX_POINTS_PER_SERIES, QueryResult, VectorSample, instant_query,
    range_query,
};
