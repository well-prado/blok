//! `serve` tells the workers of its app, over HTTP, that their database is in use (BLOK-491, ADR
//! 0078). Workers whose database sleeps hear no `NOTIFY`: a suspended Postgres ends every `LISTEN`,
//! and opening one wakes it. With `BLOK_WORKERS_URL` (where the app's `serve --workers` answers) and
//! `BLOK_WORKERS_TOKEN` on the server of the routes, and the same token on the workers, each use of
//! the database here ends their rest, so a job queued here runs as if they had never slept.
//!
//! - `POST /__blok/wake` with the token as bearer: `204`, or `409` from a process without workers.
//! - While the routes are in use one notice goes every [`AGAIN`], less than the 30 s a worker waits
//!   before it rests.
//! - A notice that fails is sent again every few seconds. When none got through yet, or none does for
//!   [`LOST_AFTER`], that leaves the mark that keeps the workers from resting next time. If the server ends before one gets through, the work it queued waits
//!   for the end of the rest, at most the workers' `BLOK_DB_REST`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use blok_domain::BlokError;
use blok_engine::rest;
use blok_server::operator::Secret;
use blok_store_sql::SqlStore;

const PATH: &str = "/__blok/wake";
/// The least time between two notices that got through.
const AGAIN: Duration = Duration::from_secs(10);
const TRY_AGAIN: Duration = Duration::from_secs(2);
/// How long notices fail, after one got through, before the workers may no longer count on them. A
/// platform that stops this server may cut its way to the workers first (Azure does), about 20 s
/// before it ends: a mark left then would keep their database awake for days (BLOK-693).
const LOST_AFTER: Duration = Duration::from_mins(1);
const TIMEOUT: Duration = Duration::from_secs(5);

/// A variable's text, unless it is blank.
fn var(name: &str) -> Option<String> {
    let raw = std::env::var(name).ok()?;
    let text = raw.trim();
    (!text.is_empty()).then(|| text.to_owned())
}

/// Before the stores open: a server that will tell the workers elsewhere says so on its database,
/// and may leave it alone while they are on it (BLOK-682).
pub(crate) fn share_the_database(workers: bool) {
    if !workers && matches!(Teller::from_env(), Ok(Some(_))) {
        rest().share();
    }
}

/// Tells the workers at one address.
pub(crate) struct Teller {
    url: String,
    token: Secret,
    client: reqwest::Client,
}

impl Teller {
    /// `BLOK_WORKERS_URL` and `BLOK_WORKERS_TOKEN`; one without the other is refused.
    pub(crate) fn from_env() -> Result<Option<Self>, BlokError> {
        Self::new(var("BLOK_WORKERS_URL"), var("BLOK_WORKERS_TOKEN"))
    }

    fn new(url: Option<String>, token: Option<String>) -> Result<Option<Self>, BlokError> {
        let (url, token) = match (url, token) {
            (Some(url), Some(token)) => (url, token),
            (Some(_), None) => {
                return Err(BlokError::invalid_input(
                    "BLOK_WORKERS_URL is set without BLOK_WORKERS_TOKEN: give the routes and the workers the same token.",
                    "cli.serve",
                ));
            }
            (None, _) => return Ok(None),
        };
        let client = reqwest::Client::builder()
            .user_agent(concat!("blokctl/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TIMEOUT)
            .build()
            .map_err(|e| BlokError::unexpected(e.to_string(), "cli.serve"))?;
        Ok(Some(Self {
            url: format!("{}{PATH}", url.trim_end_matches('/')),
            token: Secret(token),
            client,
        }))
    }

    /// Sends a notice at each use of the database, until the task is stopped.
    pub(crate) fn spawn(self, sql: Arc<SqlStore>) -> tokio::task::JoinHandle<()> {
        eprintln!(
            "blok: the workers hear at {} that work was queued",
            self.url
        );
        tokio::spawn(async move {
            // Whether the workers may count on being told, as the database says; unknown at first.
            let mut told: Option<bool> = None;
            loop {
                rest().next_use().await;
                let since = Instant::now();
                let mut warned = told == Some(false);
                while let Err(missed) = self.tell().await {
                    if !warned && missed.worth_saying(since.elapsed()) {
                        warned = true;
                        eprintln!(
                            "[blok] warn: the workers at {} were not told of new work: {}; trying again every {} s",
                            self.url,
                            missed.why,
                            TRY_AGAIN.as_secs()
                        );
                    }
                    if lost(told, since.elapsed()) {
                        told = mark(sql.say_no_workers()).await.then_some(false).or(told);
                    }
                    tokio::time::sleep(TRY_AGAIN).await;
                }
                if told != Some(true) && mark(sql.workers_are_told()).await {
                    told = Some(true);
                }
                tokio::time::sleep(AGAIN).await;
            }
        })
    }

    async fn tell(&self) -> Result<(), Missed> {
        let sent = self.client.post(&self.url).bearer_auth(&self.token.0);
        let answer = sent.send().await.map_err(|e| Missed {
            why: e.to_string(),
            refused: false,
        })?;
        let status = answer.status();
        if status.is_success() {
            return Ok(());
        }
        Err(Missed {
            why: match status {
                StatusCode::CONFLICT => "that process runs no workers".to_owned(),
                status => format!("HTTP {status}"),
            },
            refused: status.is_client_error(),
        })
    }
}

/// A notice that did not get through.
#[derive(Debug)]
struct Missed {
    why: String,
    /// The other side answered no (a wrong token, no workers there), so trying again changes nothing.
    refused: bool,
}

impl Missed {
    /// Whether the log says it, once notices have failed for `failing`. One that finds the workers
    /// away for a moment, or this server already cut off as it ends, is no news (BLOK-740).
    fn worth_saying(&self, failing: Duration) -> bool {
        self.refused || failing >= LOST_AFTER
    }
}

/// Whether the workers must hear that they are not told: `told` is what the database says, and the
/// notices have failed for `failing`.
fn lost(told: Option<bool>, failing: Duration) -> bool {
    match told {
        None => true,
        Some(true) => failing >= LOST_AFTER,
        Some(false) => false,
    }
}

/// Writes the mark, which is no use of the database; whether it is written.
async fn mark(write: impl Future<Output = Result<(), BlokError>>) -> bool {
    match rest().looking(write).await {
        Ok(()) => true,
        Err(err) => {
            eprintln!("[blok] warn: {}", err.message);
            false
        }
    }
}

/// What `POST /__blok/wake` works on.
#[derive(Clone)]
struct Ear {
    token: Secret,
    workers: bool,
}

/// Puts `POST /__blok/wake` in front of `router` when `BLOK_WORKERS_TOKEN` is set.
pub(crate) fn mount(router: Router, workers: bool) -> Router {
    match var("BLOK_WORKERS_TOKEN") {
        Some(token) => with_ear(router, token, workers),
        None => router,
    }
}

fn with_ear(router: Router, token: String, workers: bool) -> Router {
    let token = Secret(token);
    let ear = Ear { token, workers };
    blok_server::around(router, axum::middleware::from_fn_with_state(ear, hear))
}

async fn hear(State(ear): State<Ear>, req: Request, next: Next) -> Response {
    if req.method() != Method::POST || req.uri().path() != PATH {
        return next.run(req).await;
    }
    if !super::frozen::holds(&ear.token, req.headers()) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !ear.workers {
        return StatusCode::CONFLICT.into_response();
    }
    rest().wake();
    blok_engine::wakeups().wake("");
    StatusCode::NO_CONTENT.into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_cut_off_as_it_ends_leaves_no_mark() {
        let (first, ending) = (Duration::ZERO, Duration::from_secs(30));
        assert!(lost(None, first), "none got through yet");
        assert!(!lost(Some(true), first) && !lost(Some(true), ending));
        assert!(lost(Some(true), LOST_AFTER));
        assert!(!lost(Some(false), LOST_AFTER), "it is written");
    }

    async fn workers(token: &str, workers: bool) -> String {
        let app = with_ear(Router::new(), token.to_owned(), workers);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await });
        url
    }

    fn teller(url: String, token: &str) -> Teller {
        let token = Some(token.to_owned());
        Teller::new(Some(url), token).unwrap().unwrap()
    }

    #[test]
    fn an_address_needs_a_token() {
        assert!(Teller::new(Some("http://w".to_owned()), None).is_err());
        assert!(Teller::new(None, Some("t".to_owned())).unwrap().is_none());
    }

    #[tokio::test]
    async fn only_workers_take_a_notice_and_only_with_the_token() {
        let runs = blok_engine::wakeups().runs();
        let url = workers("t", true).await;
        let wrong = teller(url.clone(), "other").tell().await.unwrap_err();
        assert!(wrong.refused, "{wrong:?}");
        assert!(!runs.has_changed().unwrap());
        teller(url, "t").tell().await.unwrap();
        assert!(runs.has_changed().unwrap());
        let refused = teller(workers("t", false).await, "t").tell().await;
        let refused = refused.unwrap_err();
        assert!(refused.why.contains("no workers") && refused.refused);
    }

    #[tokio::test]
    async fn workers_away_for_a_moment_are_no_news_and_a_refusal_is() {
        let away = teller("http://127.0.0.1:1".to_owned(), "t").tell().await;
        let away = away.unwrap_err();
        assert!(!away.worth_saying(Duration::ZERO), "{away:?}");
        assert!(!away.worth_saying(Duration::from_secs(30)), "as it ends");
        assert!(away.worth_saying(LOST_AFTER), "it goes on");
        let refused = teller(workers("t", true).await, "other").tell().await;
        assert!(refused.unwrap_err().worth_saying(Duration::ZERO));
    }
}
