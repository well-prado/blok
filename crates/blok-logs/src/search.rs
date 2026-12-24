//! Searching a team's day indexes: label filters, a time range, and query text in a subset of
//! tantivy's query syntax, newest line first.

use std::ops::Bound;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tantivy::collector::TopDocs;
use tantivy::query::{
    AllQuery, BooleanQuery, Occur, Query as TantivyQuery, QueryParser, RangeQuery, TermQuery,
};
use tantivy::schema::{IndexRecordOption, Value};
use tantivy::tokenizer::TokenizerManager;
use tantivy::{DocAddress, Order, TantivyDocument, Term};

use crate::Error;
use crate::index::{DayIndex, Fields, QUERY_FIELDS, schema};
use crate::line::Hit;

/// The most lines one search returns.
pub const MAX_LIMIT: usize = 10_000;

/// A search of one team's lines. Every set filter must match; the team is not part of it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Query {
    /// Query text: terms, `"phrases"`, `AND`/`OR`/`NOT` (also `+term`/`-term`), parentheses, and
    /// `field:value` for the fields in [`QUERY_FIELDS`]. Bare terms search the message and all
    /// must match.
    pub text: String,
    /// Any of these levels (empty: every level).
    pub levels: Vec<String>,
    pub app: Option<String>,
    pub environment: Option<String>,
    pub replica: Option<String>,
    pub source: Option<String>,
    pub trace_id: Option<String>,
    pub run_id: Option<String>,
    /// Labels that must all be set to these values.
    pub labels: Vec<(String, String)>,
    /// Inclusive start, in ns since the Unix epoch.
    pub start_ns: Option<i64>,
    /// Exclusive end, in ns since the Unix epoch.
    pub end_ns: Option<i64>,
    /// How many lines at most (0: 100; capped at [`MAX_LIMIT`]).
    pub limit: usize,
}

impl Query {
    fn limit(&self) -> usize {
        if self.limit == 0 {
            100
        } else {
            self.limit.min(MAX_LIMIT)
        }
    }
}

/// Refuses a `name:` in the query text that is not one of [`QUERY_FIELDS`] (outside quotes).
fn check_field_names(text: &str) -> Result<(), Error> {
    let mut in_quotes = false;
    let mut word = String::new();
    for c in text.chars() {
        if c == '"' {
            in_quotes = !in_quotes;
            word.clear();
        } else if in_quotes {
        } else if c.is_alphanumeric() || c == '_' || c == '.' {
            word.push(c);
        } else if c == ':' && !word.is_empty() {
            if !QUERY_FIELDS.contains(&word.as_str()) {
                return Err(Error::InvalidQuery(format!(
                    "unknown field `{word}` (allowed: {})",
                    QUERY_FIELDS.join(", ")
                )));
            }
            word.clear();
        } else {
            word.clear();
        }
    }
    Ok(())
}

/// Builds the tantivy query of a [`Query`]; the same query runs on every day (one schema).
pub(crate) fn build(query: &Query) -> Result<Box<dyn TantivyQuery>, Error> {
    let (schema, f) = schema();
    let mut must: Vec<Box<dyn TantivyQuery>> = Vec::new();
    if !query.text.trim().is_empty() {
        check_field_names(&query.text)?;
        let mut parser = QueryParser::new(schema, vec![f.message], TokenizerManager::default());
        parser.set_conjunction_by_default();
        let parsed = parser
            .parse_query(&query.text)
            .map_err(|e| Error::InvalidQuery(e.to_string()))?;
        must.push(with_positive_clause(parsed.as_ref()));
    }
    must.extend(filters(query, &f));
    if query.start_ns.is_some() || query.end_ns.is_some() {
        let lower = query.start_ns.map_or(Bound::Unbounded, |t| {
            Bound::Included(Term::from_field_i64(f.time, t))
        });
        let upper = query.end_ns.map_or(Bound::Unbounded, |t| {
            Bound::Excluded(Term::from_field_i64(f.time, t))
        });
        must.push(Box::new(RangeQuery::new(lower, upper)));
    }
    if must.is_empty() {
        return Ok(Box::new(AllQuery));
    }
    Ok(Box::new(BooleanQuery::new(
        must.into_iter().map(|q| (Occur::Must, q)).collect(),
    )))
}

/// tantivy's parser turns `a AND NOT b` into `+a +(-b)`, and a boolean query of only `MustNot`
/// clauses matches nothing. Gives every such query an all-documents clause to subtract from.
fn with_positive_clause(query: &dyn TantivyQuery) -> Box<dyn TantivyQuery> {
    let Some(boolean) = query.downcast_ref::<BooleanQuery>() else {
        return query.box_clone();
    };
    let mut clauses: Vec<(Occur, Box<dyn TantivyQuery>)> = boolean
        .clauses()
        .iter()
        .map(|(occur, sub)| (*occur, with_positive_clause(sub.as_ref())))
        .collect();
    if clauses.iter().all(|(occur, _)| *occur == Occur::MustNot) {
        clauses.push((Occur::Must, Box::new(AllQuery)));
    }
    Box::new(BooleanQuery::with_minimum_required_clauses(
        clauses,
        boolean.get_minimum_number_should_match(),
    ))
}

fn term(field: tantivy::schema::Field, value: &str) -> Box<dyn TantivyQuery> {
    Box::new(TermQuery::new(
        Term::from_field_text(field, value),
        IndexRecordOption::Basic,
    ))
}

fn filters(query: &Query, f: &Fields) -> Vec<Box<dyn TantivyQuery>> {
    let mut out: Vec<Box<dyn TantivyQuery>> = Vec::new();
    let fixed = [
        (f.app, &query.app),
        (f.environment, &query.environment),
        (f.replica, &query.replica),
        (f.source, &query.source),
        (f.trace_id, &query.trace_id),
        (f.run_id, &query.run_id),
    ];
    for (field, value) in fixed {
        if let Some(value) = value {
            let value = if field == f.trace_id {
                value.to_ascii_lowercase()
            } else {
                value.clone()
            };
            out.push(term(field, &value));
        }
    }
    for (key, value) in &query.labels {
        out.push(term(f.label, &format!("{key}={value}")));
    }
    if !query.levels.is_empty() {
        let any = query
            .levels
            .iter()
            .map(|l| {
                (
                    Occur::Should,
                    term(f.level, &crate::line::normalize_level(l)),
                )
            })
            .collect();
        out.push(Box::new(BooleanQuery::new(any)));
    }
    out
}

/// Runs a built query over the days (newest first), merging their newest lines.
pub(crate) fn run(
    days: &[Arc<DayIndex>],
    query: &Query,
    built: &dyn TantivyQuery,
) -> Result<Vec<Hit>, Error> {
    let limit = query.limit();
    let doc_field = schema().1.doc;
    let mut hits: Vec<(i64, Hit)> = Vec::new();
    let mut ordered: Vec<(Arc<DayIndex>, crate::index::DayMeta)> =
        days.iter().map(|d| (d.clone(), d.meta())).collect();
    ordered.sort_by_key(|(_, m)| std::cmp::Reverse(m.max_ns));
    for (day, meta) in ordered {
        if meta.lines == 0 || !overlaps(&meta, query) {
            continue;
        }
        if hits.len() >= limit && hits.last().is_some_and(|(t, _)| *t > meta.max_ns) {
            break;
        }
        let searcher = day.reader.searcher();
        let collector = TopDocs::with_limit(limit).order_by_fast_field::<i64>("time", Order::Desc);
        let found: Vec<(Option<i64>, DocAddress)> = searcher.search(built, &collector)?;
        for (time, address) in found {
            let doc: TantivyDocument = searcher.doc(address)?;
            let Some(json) = doc.get_first(doc_field).and_then(|v| v.as_str()) else {
                continue;
            };
            let hit: Hit = serde_json::from_str(json).map_err(|e| Error::Corrupt(e.to_string()))?;
            hits.push((time.unwrap_or(hit.line.time_ns), hit));
        }
        hits.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.seq.cmp(&a.1.seq)));
        hits.truncate(limit);
    }
    Ok(hits.into_iter().map(|(_, hit)| hit).collect())
}

pub(crate) fn overlaps(meta: &crate::index::DayMeta, query: &Query) -> bool {
    query.start_ns.is_none_or(|s| meta.max_ns >= s) && query.end_ns.is_none_or(|e| meta.min_ns < e)
}

#[allow(unknown_lints, clippy::assert_is_empty)]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_fields_may_be_named() {
        assert!(check_field_names("level:error AND app:shop").is_ok());
        assert!(check_field_names(r#"message:"team:other""#).is_ok());
        assert!(check_field_names("team:other").is_err());
        assert!(check_field_names("doc:x").is_err());
        assert!(check_field_names("time:[0 TO 1]").is_err());
    }
}
