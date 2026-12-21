//! The one error type of the crate, with the Prometheus HTTP API `errorType` and status it maps to.

use std::fmt;

/// Why a query, a scrape body or a series source failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The query does not parse or does not type check (Prometheus `bad_data`, 400).
    Parse(String),
    /// Valid PromQL outside the subset this crate evaluates (`unsupported_query`, 422). ADR 0047:
    /// a query BLOK cannot answer exactly is refused, never answered with a different number.
    Unsupported(String),
    /// The query parsed but its evaluation failed, e.g. two series with the same labels after
    /// `__name__` was dropped (Prometheus `execution`, 422).
    Eval(String),
    /// The parameters of a query are wrong, e.g. a range query with `step <= 0` (`bad_data`, 400).
    BadRequest(String),
    /// The series source failed (`internal`, 500).
    Source(String),
    /// A scrape body is not in the Prometheus text exposition format.
    Scrape(String),
}

impl Error {
    /// The Prometheus HTTP API `errorType` of this error.
    pub fn error_type(&self) -> &'static str {
        match self {
            Self::Parse(_) | Self::BadRequest(_) | Self::Scrape(_) => "bad_data",
            Self::Unsupported(_) => "unsupported_query",
            Self::Eval(_) => "execution",
            Self::Source(_) => "internal",
        }
    }

    /// The HTTP status a server answers this error with.
    pub fn http_status(&self) -> u16 {
        match self {
            Self::Parse(_) | Self::BadRequest(_) | Self::Scrape(_) => 400,
            Self::Unsupported(_) | Self::Eval(_) => 422,
            Self::Source(_) => 500,
        }
    }

    /// The message alone, without the kind.
    pub fn message(&self) -> &str {
        match self {
            Self::Parse(m)
            | Self::Unsupported(m)
            | Self::Eval(m)
            | Self::BadRequest(m)
            | Self::Source(m)
            | Self::Scrape(m) => m,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Self::Parse(_) => "parse error",
            Self::Unsupported(_) => "unsupported query",
            Self::Eval(_) => "execution error",
            Self::BadRequest(_) => "bad request",
            Self::Source(_) => "series source error",
            Self::Scrape(_) => "scrape parse error",
        };
        write!(f, "{kind}: {}", self.message())
    }
}

impl std::error::Error for Error {}
