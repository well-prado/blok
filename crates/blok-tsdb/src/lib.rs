//! `blok-tsdb`: BLOK's embedded time-series store (CLOUD-10; BLOK Cloud ADR 0047, "Metrics —
//! where the series live and how they are queried").
//!
//! - **Ingest**: [`Tsdb::ingest_scrape`] parses a Prometheus text exposition (a BLOK app's
//!   `/metrics`) and adds the target's labels; [`Tsdb::append`] stores one sample.
//! - **Durability**: appends go to an in-memory head and a write-ahead log `fsync`ed every
//!   [`TsdbOptions::flush_interval`] (10 s); a crash loses at most that interval.
//! - **Blocks**: the head is cut into immutable 2 h blocks of Gorilla-compressed chunks, written
//!   to a temporary directory and renamed; adjacent blocks are compacted, old raw blocks are
//!   downsampled to 5 minutes, and blocks past retention are deleted whole.
//! - **Tenancy**: every series carries `team` and `app`; each team has a series cap
//!   (`series_limit`), and [`Tsdb::team`] gives a view that cannot leave its team.
//! - **Query**: [`Tsdb::select`] with [`Matcher`]s (Prometheus semantics, anchored regexes),
//!   [`Tsdb::series`], [`Tsdb::label_names`], [`Tsdb::label_values`]; the `PromQL` engine
//!   (`blok-promql`) builds on these.
//!
//! The store is synchronous and owns no thread: the caller drives [`Tsdb::flush`] and
//! [`Tsdb::maintain`] from its own timers.

mod bits;
mod block;
pub mod chunk;
mod db;
mod error;
pub mod exposition;
mod fsutil;
mod head;
mod maintenance;
pub mod model;
mod query;
mod wal;

pub use block::BlockMeta;
pub use db::{Tsdb, TsdbOptions};
pub use error::TsdbError;
pub use exposition::{ExpositionSample, parse_exposition};
pub use maintenance::{MaintenanceReport, downsample_samples};
pub use model::{APP_LABEL, TEAM_LABEL};
pub use model::{
    IngestReport, Labels, MatchOp, Matcher, Sample, Series, Stats, is_stale, stale_nan,
};
pub use query::TeamView;
