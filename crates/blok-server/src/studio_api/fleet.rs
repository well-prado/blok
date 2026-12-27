//! Numbers and log lines of an app with several processes (BLOK-456). With `--backend blok` each
//! process keeps its own, so a question goes to each through the app's database, as the asks of a
//! Studio elsewhere do ([`super::apart`]), and the answers become one. A process that does not
//! answer is named beside what the others said, never left out in silence.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use blok_domain::BlokError;
use blok_engine::studio_access::random_hex;
use blok_engine::studio_asks::{AskState, BY_ALERTS, StudioAnswer, StudioAsk, StudioAsks};
use blok_engine::{Clock, rest};
use serde_json::{Value, json};
use tokio::task::JoinSet;
use tokio::time::Instant;

use super::observability::Answer;

/// What a process answers about itself, whoever left the question in the database.
pub(crate) const OF_ITSELF: &[&str] = &[
    "/__blok/api/metrics/part",
    "/__blok/api/logs/search",
    "/__blok/api/logs/count",
];
/// A process that works takes a question at once.
const TAKEN_WITHIN: Duration = Duration::from_secs(4);
const ANSWERED_WITHIN: Duration = Duration::from_secs(15);
/// One that did not is not waited for again for a while: it may be one that was killed, and a page
/// asks many things.
const LEFT_ALONE_MS: u64 = 20_000;
const FIRST_LOOK: Duration = Duration::from_millis(15);
const LOOKS_EVERY: Duration = Duration::from_millis(150);

/// What the project's processes keep of their own (`--backend blok`). They share a `blok.json`, so
/// one that keeps nothing says the same of all, and nobody is asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Keeps {
    pub metrics: bool,
    pub logs: bool,
}

/// The processes of the app.
pub struct Fleet {
    asks: Arc<dyn StudioAsks>,
    clock: Arc<dyn Clock>,
    /// The one this Studio runs in, which it asks directly.
    me: Option<String>,
    keeps: Keeps,
    who: &'static str,
    /// Which did not take a question, and until when they are left alone.
    quiet: Mutex<BTreeMap<String, u64>>,
}

/// A process whose part is not in the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Missing {
    pub replica: String,
    /// `no_answer`, or the code of the error it answered.
    pub why: String,
}

/// What the processes said.
#[derive(Debug, Default)]
pub(crate) struct Heard {
    /// The answers with a 200.
    pub said: Vec<String>,
    pub missing: Vec<Missing>,
    /// The question itself is wrong, in the words of the first that refused it.
    pub refused: Option<Answer>,
}

impl std::fmt::Debug for Fleet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fleet")
            .field("me", &self.me)
            .finish_non_exhaustive()
    }
}

impl Fleet {
    #[must_use]
    pub fn new(
        asks: Arc<dyn StudioAsks>,
        clock: Arc<dyn Clock>,
        me: Option<String>,
        keeps: Keeps,
    ) -> Self {
        Self {
            asks,
            clock,
            me,
            keeps,
            who: "studio",
            quiet: Mutex::default(),
        }
    }

    /// The same processes, asked by the alert rules.
    #[must_use]
    pub fn for_alerts(self) -> Self {
        Self {
            who: BY_ALERTS,
            ..self
        }
    }

    pub(crate) fn keeps(&self) -> Keeps {
        self.keeps
    }

    /// Whether this Studio is in none of the app's processes.
    pub(crate) fn is_apart(&self) -> bool {
        self.me.is_none()
    }

    /// The app's processes but this one.
    pub(crate) async fn others(&self) -> Vec<String> {
        self.known_others().await.unwrap_or_else(|err| {
            eprintln!(
                "[blok-studio] the app's processes are not known: {}",
                err.message
            );
            Vec::new()
        })
    }

    pub(crate) async fn known_others(&self) -> Result<Vec<String>, BlokError> {
        let apps = self.asks.apps(self.clock.now_ms()).await?;
        let names = apps.into_iter().map(|app| app.instance);
        Ok(names
            .filter(|name| Some(name) != self.me.as_ref())
            .collect())
    }

    /// Asks `uri` of each of `others`, all at the same time.
    pub(crate) async fn ask_each(self: &Arc<Self>, others: Vec<String>, uri: &str) -> Heard {
        let mut asked = JoinSet::new();
        for replica in others {
            let (fleet, uri) = (Arc::clone(self), uri.to_owned());
            asked.spawn(async move {
                let asking = fleet.ask(&replica, uri);
                let answer = if fleet.who == BY_ALERTS {
                    rest().looking(asking).await
                } else {
                    asking.await
                };
                (replica, answer)
            });
        }
        let mut heard = Heard::default();
        let mut answers = asked.join_all().await;
        answers.sort_by(|(a, _), (b, _)| a.cmp(b));
        for (replica, answer) in answers {
            heard.take(replica, answer);
        }
        heard
    }

    async fn ask(&self, replica: &str, uri: String) -> Option<StudioAnswer> {
        let now = self.clock.now_ms();
        if self.quiet().get(replica).is_some_and(|until| *until > now) {
            return None;
        }
        let id = random_hex().ok()?;
        let good_for = u64::try_from(TAKEN_WITHIN.as_millis()).unwrap_or(u64::MAX);
        let ask = StudioAsk {
            id: id.clone(),
            at_ms: now,
            until_ms: now + good_for,
            who: self.who.to_owned(),
            method: "GET".to_owned(),
            uri,
            idempotency_key: None,
            body: String::new(),
            again: true,
            for_app: Some(replica.to_owned()),
            tries: 0,
        };
        if let Err(err) = self.asks.add_ask(&ask).await {
            eprintln!("[blok-studio] {replica} was not asked: {}", err.message);
            return None;
        }
        self.answer_to(&id, replica).await
    }

    async fn answer_to(&self, id: &str, replica: &str) -> Option<StudioAnswer> {
        let asked = Instant::now();
        let mut look = FIRST_LOOK;
        while asked.elapsed() < ANSWERED_WITHIN {
            tokio::time::sleep(look).await;
            look = (look * 2).min(LOOKS_EVERY);
            match self.asks.ask_state(id).await {
                Ok(AskState::Answered(answer)) => {
                    // Retention drops it later when this fails.
                    let _ = self.asks.forget_ask(id).await;
                    self.quiet().remove(replica);
                    return Some(answer);
                }
                Ok(AskState::Waiting) if asked.elapsed() >= TAKEN_WITHIN => {
                    if self.asks.take_back_ask(id).await.unwrap_or(false) {
                        break;
                    }
                }
                Ok(AskState::Gone) => break,
                Ok(AskState::Waiting | AskState::Taken) | Err(_) => {}
            }
        }
        let until = self.clock.now_ms() + LEFT_ALONE_MS;
        self.quiet().insert(replica.to_owned(), until);
        None
    }

    fn quiet(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, u64>> {
        let mut quiet = self.quiet.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.clock.now_ms();
        quiet.retain(|_, until| *until > now);
        quiet
    }
}

impl Heard {
    /// Counts in what `replica` answered. One that keeps nothing of the kind is not missing.
    pub(crate) fn take(&mut self, replica: String, answer: Option<StudioAnswer>) {
        let Some(answer) = answer else {
            let why = "no_answer".to_owned();
            self.missing.push(Missing { replica, why });
            return;
        };
        if answer.status == 200 {
            self.said.push(answer.body);
            return;
        }
        let body: Value = serde_json::from_str(&answer.body).unwrap_or_default();
        let kind = body["errorType"]
            .as_str()
            .or_else(|| body["error"].as_str());
        let why = kind.unwrap_or("unknown").to_owned();
        match (answer.status, why.as_str()) {
            (404, "no_backend") => {}
            (400 | 422, _) if self.refused.is_none() => {
                self.refused = Some(Answer {
                    status: answer.status,
                    body: answer.body,
                });
            }
            _ => self.missing.push(Missing { replica, why }),
        }
    }

    /// `body` of an answer, saying whose part is not in it.
    pub(crate) fn over(self, mut body: Value) -> Response {
        if self.missing.is_empty() {
            return axum::Json(body).into_response();
        }
        let missing = self.missing.iter();
        let names: Vec<&str> = missing.clone().map(|m| m.replica.as_str()).collect();
        let warning = format!(
            "{} of the app's processes did not answer: {}",
            names.len(),
            names.join(", ")
        );
        match body["warnings"].as_array_mut() {
            Some(warnings) => warnings.push(json!(warning)),
            None => body["warnings"] = json!([warning]),
        }
        body["missing"] = missing
            .map(|m| json!({ "replica": m.replica, "why": m.why }))
            .collect();
        axum::Json(body).into_response()
    }

    /// Why there is nothing to show, when nobody said anything.
    pub(crate) fn nothing(self) -> Option<Response> {
        if let Some(refused) = self.refused {
            return Some(refused.into_response());
        }
        if !self.said.is_empty() || self.missing.is_empty() {
            return None;
        }
        let message = "No process of the app answered. Try again in a moment.";
        Some(unavailable("app_did_not_answer", message))
    }
}

pub(crate) fn unavailable(kind: &str, message: &str) -> Response {
    let body = json!({ "status": "error", "errorType": kind, "error": message });
    (StatusCode::SERVICE_UNAVAILABLE, axum::Json(body)).into_response()
}

/// The newest `limit` lines of what each process found.
pub(crate) fn one_search(said: &[String], limit: usize) -> Value {
    let mut lines: Vec<Value> = Vec::new();
    for body in said {
        let mut body: Value = serde_json::from_str(body).unwrap_or_default();
        if let Some(found) = body["lines"].as_array_mut() {
            lines.append(found);
        }
    }
    // Stable: lines of the same instant stay as their process wrote them.
    lines.sort_by_key(|line| std::cmp::Reverse(line["time"].as_i64()));
    lines.truncate(limit);
    json!({ "lines": lines })
}

/// What each process counted, added up, with the `limit` largest values of `by`.
pub(crate) fn one_count(said: &[String], limit: usize, by: Option<&str>) -> Value {
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    let mut kind = json!("vector");
    let mut cut = false;
    for body in said {
        let mut body: Value = serde_json::from_str(body).unwrap_or_default();
        cut |= body["warnings"].is_array();
        kind = body["data"]["resultType"].take();
        let result = body["data"]["result"].as_array_mut();
        for one in result.into_iter().flatten() {
            let group = groups.entry(one["metric"].to_string()).or_default();
            group.add(one);
        }
    }
    let mut groups: Vec<Group> = groups.into_values().collect();
    groups.sort_by(|a, b| b.total().total_cmp(&a.total()));
    let more = groups.len().saturating_sub(limit);
    let result: Vec<Value> = groups.iter().take(limit).map(Group::shown).collect();
    let mut body = json!({ "status": "success", "data": { "resultType": kind, "result": result } });
    let by = by.unwrap_or_default();
    let mut warnings = Vec::new();
    if more > 0 {
        warnings.push(format!("{more} more values of {by} are not shown"));
    }
    if cut {
        warnings.push(format!(
            "A process has more values of {by} than it sends, so the smallest here may lack lines"
        ));
    }
    if !warnings.is_empty() {
        body["warnings"] = json!(warnings);
    }
    body
}

/// One value of `by`: its points by time, each time as it was written.
#[derive(Default)]
struct Group {
    metric: Value,
    points: BTreeMap<i64, (Value, f64)>,
    /// One value for the whole time, and no list of them.
    is_one: bool,
}

impl Group {
    fn add(&mut self, one: &Value) {
        self.metric = one["metric"].clone();
        self.is_one = one["value"].is_array();
        let alone = std::iter::once(&one["value"]).filter(|v| v.is_array());
        let many = one["values"].as_array().into_iter().flatten();
        for point in alone.chain(many) {
            let at = point[0].as_f64().unwrap_or_default();
            let value = point[1].as_str().and_then(|v| v.parse::<f64>().ok());
            // A time in seconds, far below what a float counts in ms.
            #[allow(clippy::cast_possible_truncation)]
            let key = (at * 1000.0).round() as i64;
            let here = self.points.entry(key).or_insert((point[0].clone(), 0.0));
            here.1 += value.unwrap_or_default();
        }
    }

    fn total(&self) -> f64 {
        self.points.values().map(|(_, value)| value).sum()
    }

    fn shown(&self) -> Value {
        let mut points = self
            .points
            .values()
            .map(|(at, value)| json!([at, value.to_string()]));
        if self.is_one {
            return json!({ "metric": self.metric, "value": points.next() });
        }
        let points: Vec<Value> = points.collect();
        json!({ "metric": self.metric, "values": points })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(all: &[Value]) -> Vec<String> {
        all.iter().map(ToString::to_string).collect()
    }

    fn answer(status: u16, body: &Value) -> StudioAnswer {
        StudioAnswer {
            status,
            content_type: String::new(),
            body: body.to_string(),
        }
    }

    #[test]
    fn counts_are_added_and_the_largest_values_stay() {
        let of = |groups: &Value| json!({ "data": { "resultType": "matrix", "result": groups } });
        let one = of(&json!([
            { "metric": { "app": "shop" }, "values": [[60, "1"], [120, "2"]] },
            { "metric": { "app": "mail" }, "values": [[60, "1"]] },
        ]));
        let other = of(&json!([
            { "metric": { "app": "shop" }, "values": [[120, "0.5"]] },
            { "metric": { "app": "pix" }, "values": [[60, "9"]] },
        ]));
        let got = one_count(&texts(&[one, other]), 2, Some("app"));
        let want = json!([
            { "metric": { "app": "pix" }, "values": [[60, "9"]] },
            { "metric": { "app": "shop" }, "values": [[60, "1"], [120, "2.5"]] },
        ]);
        assert_eq!(
            got["data"],
            json!({ "resultType": "matrix", "result": want })
        );
        assert_eq!(
            got["warnings"],
            json!(["1 more values of app are not shown"])
        );
    }

    #[test]
    fn the_newest_lines_of_all_come_first() {
        let line = |time: u64| json!({ "time": time });
        let said = texts(&[
            json!({ "lines": [line(9), line(3)] }),
            json!({ "lines": [line(7), line(1)] }),
        ]);
        let got = one_search(&said, 3);
        assert_eq!(got, json!({ "lines": [line(9), line(7), line(3)] }));
    }

    #[test]
    fn who_did_not_answer_is_named_and_who_keeps_nothing_is_not() {
        let mut heard = Heard::default();
        heard.take("a".to_owned(), None);
        heard.take(
            "b".to_owned(),
            Some(answer(404, &json!({ "errorType": "no_backend" }))),
        );
        heard.take(
            "c".to_owned(),
            Some(answer(403, &json!({ "error": "forbidden" }))),
        );
        let missing: Vec<_> = heard
            .missing
            .iter()
            .map(|m| (&*m.replica, &*m.why))
            .collect();
        assert_eq!(missing, [("a", "no_answer"), ("c", "forbidden")]);
        assert_eq!(heard.nothing().map(|r| r.status().as_u16()), Some(503));

        let mut heard = Heard::default();
        heard.take(
            "a".to_owned(),
            Some(answer(400, &json!({ "errorType": "bad_data" }))),
        );
        assert_eq!(heard.nothing().map(|r| r.status().as_u16()), Some(400));
        assert!(Heard::default().nothing().is_none());
    }
}
