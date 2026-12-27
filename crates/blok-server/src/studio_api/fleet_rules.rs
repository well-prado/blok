//! The numbers of every process of the app under the alert rules (BLOK-555). One process evaluates
//! them all; it asks each other one once for what all the rules due need, and works each answer out
//! over all of them, as Studio does for a chart ([`super::fleet`]).

use std::collections::BTreeMap;
use std::sync::Arc;

use blok_domain::{BlokError, ErrorCategory};
use blok_promql::{Engine, Part, QueryResult, When};
use serde_json::{Value, json};

use super::fleet::Fleet;
use super::observability::{Answer, MetricsBackend, uri};

/// The most text of queries in one ask: it is an address, percent-encoded.
const ASK_MOST: usize = 12_000;

/// By query, the answer or why there is none.
type Answers = BTreeMap<String, Result<QueryResult, String>>;

/// What the rules' queries give over the app's processes.
#[derive(Debug, Default)]
pub struct Together {
    pub answers: Answers,
    /// The processes whose numbers are not in the answers.
    pub missing: Vec<String>,
    /// How many processes the app has.
    pub of: usize,
}

impl Fleet {
    /// `queries` at `at_ms` over this process's `own` numbers and those of the others; `None` when
    /// it is the only one.
    pub async fn instants(
        self: &Arc<Self>,
        own: Arc<dyn MetricsBackend>,
        queries: Vec<String>,
        at_ms: i64,
    ) -> Result<Option<Together>, BlokError> {
        let others = self.known_others().await?;
        if others.is_empty() {
            return Ok(None);
        }
        let mut all = Together {
            of: others.len() + 1,
            ..Together::default()
        };
        for some in in_asks(queries) {
            let asks = [
                ("queries", json!(some).to_string()),
                ("at", at_ms.to_string()),
            ];
            let uri = uri("metrics/part", &asks);
            let heard = self.ask_each(others.clone(), &uri).await;
            let own = Arc::clone(&own);
            let worked = move || over_all(own.as_ref(), some, at_ms, &heard.said);
            // Reads files, and adds up many points.
            let worked = tokio::task::spawn_blocking(worked).await;
            let (answers, unread) = worked.map_err(|_| failed())?;
            all.answers.extend(answers);
            let missing = heard.missing.into_iter().map(|m| m.replica);
            all.missing.extend(missing);
            // Refused or unreadable: a process of another version.
            let refused = heard.refused.map(|_| "one of another version".to_owned());
            all.missing.extend(refused);
            if unread > 0 {
                all.missing.push(format!("{unread} of another version"));
            }
        }
        all.missing.sort();
        all.missing.dedup();
        Ok(Some(all))
    }
}

fn failed() -> BlokError {
    let message = "the rules' queries failed";
    BlokError::new(
        "metrics_query_failed",
        message,
        "alerting.query",
        ErrorCategory::Internal,
    )
}

fn in_asks(queries: Vec<String>) -> Vec<Vec<String>> {
    let mut asks: Vec<Vec<String>> = Vec::new();
    let mut size = 0;
    for query in queries {
        size += query.len();
        if let Some(ask) = asks.last_mut().filter(|_| size <= ASK_MOST) {
            ask.push(query);
        } else {
            size = query.len();
            asks.push(vec![query]);
        }
    }
    asks
}

/// Each query over `own` and what the others `said`, and how many of them could not be read.
fn over_all(
    own: &dyn MetricsBackend,
    queries: Vec<String>,
    at_ms: i64,
    said: &[String],
) -> (Answers, usize) {
    let when = When::At(at_ms);
    let read = said.iter().filter_map(|body| parts_in(body, queries.len()));
    let others: Vec<Vec<Part>> = read.collect();
    let unread = said.len() - others.len();
    let mut others: Vec<_> = others.into_iter().map(Vec::into_iter).collect();
    let answer = |query: String| {
        let theirs: Vec<Part> = others.iter_mut().filter_map(Iterator::next).collect();
        let result = part_of(own, &query, when).and_then(|mine| {
            let parts = std::iter::once(mine).chain(theirs).collect();
            let whole = Engine::default().whole(&query, when, parts);
            whole.map_err(|err| err.to_string())
        });
        (query, result)
    };
    (queries.into_iter().map(answer).collect(), unread)
}

fn part_of(own: &dyn MetricsBackend, query: &str, when: When) -> Result<Part, String> {
    let answer = own.part(query, when);
    if answer.status == 200 {
        return Part::from_json(&answer.body).map_err(|err| err.to_string());
    }
    let body: Value = serde_json::from_str(&answer.body).unwrap_or_default();
    Err(body["error"].as_str().unwrap_or(&answer.body).to_owned())
}

/// The parts of `queries`, in their order, as another process asked for them. One that fails is
/// empty: whoever asked has the same query and says why.
pub(super) fn parts_of(own: &dyn MetricsBackend, queries: &[String], when: When) -> Answer {
    let part = |query: &String| {
        let answer = own.part(query, when);
        (answer.status == 200).then_some(answer.body)
    };
    let parts: Vec<Option<String>> = queries.iter().map(part).collect();
    let body = json!({ "parts": parts }).to_string();
    Answer { status: 200, body }
}

fn parts_in(body: &str, count: usize) -> Option<Vec<Part>> {
    let body: Value = serde_json::from_str(body).ok()?;
    let parts = body["parts"].as_array().filter(|p| p.len() == count)?;
    let read = |part: &Value| match part.as_str() {
        Some(text) => Part::from_json(text).ok(),
        None => Some(Part::default()),
    };
    parts.iter().map(read).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_queries_go_in_asks_that_fit_an_address() {
        let long = "x".repeat(5_000);
        let queries: Vec<String> = (0..7).map(|n| format!("{n}{long}")).collect();
        let asks = in_asks(queries.clone());
        assert_eq!(asks.iter().map(Vec::len).collect::<Vec<_>>(), [2, 2, 2, 1]);
        assert_eq!(asks.concat(), queries);
        assert_eq!(in_asks(vec!["y".repeat(20_000)]).len(), 1);
    }

    #[test]
    fn what_another_version_answers_is_not_read() {
        assert!(parts_in("{\"parts\":[null]}", 2).is_none());
        assert!(parts_in("{\"parts\":[\"{}\"]}", 1).is_none());
        assert_eq!(
            parts_in("{\"parts\":[null]}", 1),
            Some(vec![Part::default()])
        );
    }
}
