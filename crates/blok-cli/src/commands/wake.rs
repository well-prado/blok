//! Wake hints (BLOK-136): a scale-to-zero platform (BLOK Cloud Hibernate) sets `BLOK_WAKE_URL`
//! and `BLOK_WAKE_TOKEN`, and `serve` tells it when the app next has work that needs it awake,
//! `POST {url}` with `{"next_at": "<RFC 3339>" | null}`: the soonest durable run retry, resume or
//! `wait` timeout and queued job (crons the platform computes itself). Each hint replaces the
//! last, so one is sent only when that time changes (checked every few seconds), and once more
//! after the drain on SIGTERM, as the app goes idle. A failed hint is logged and retried on the
//! next check; it never stops a run nor `serve`.

use std::sync::Arc;
use std::time::Duration;

use blok_domain::BlokError;
use blok_engine::rest;
use blok_store_sql::SqlStore;
use chrono::{DateTime, SecondsFormat};
use serde_json::{Value, json};
use tokio::sync::watch;

/// How often `serve` reads the next wake while awake: at most one hint per period.
pub(crate) const WAKE_CHECK_EVERY: Duration = Duration::from_secs(5);
/// Longest a hint may take, so a slow platform never holds the drain.
const WAKE_POST_TIMEOUT: Duration = Duration::from_secs(5);

/// Where hints go and the bearer token that names the app to the platform.
#[derive(Clone, PartialEq, Eq)]
pub struct WakeTarget {
    pub url: String,
    pub token: String,
}

impl std::fmt::Debug for WakeTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WakeTarget")
            .field("url", &self.url)
            .field("token", &"<redacted>")
            .finish()
    }
}

impl WakeTarget {
    /// `BLOK_WAKE_URL` and `BLOK_WAKE_TOKEN`, both set and not blank; otherwise no hints.
    pub fn from_env() -> Option<Self> {
        Self::from_vars(
            std::env::var("BLOK_WAKE_URL").ok(),
            std::env::var("BLOK_WAKE_TOKEN").ok(),
        )
    }

    pub fn from_vars(url: Option<String>, token: Option<String>) -> Option<Self> {
        let url = url.map(|u| u.trim().to_owned()).filter(|u| !u.is_empty())?;
        let token = token
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty())?;
        Some(Self { url, token })
    }
}

/// The body of a hint: `next_at` as RFC 3339 in UTC, or null when nothing is scheduled.
pub fn hint_body(next_at_ms: Option<u64>) -> Value {
    let at = next_at_ms
        .and_then(|ms| i64::try_from(ms).ok())
        .and_then(DateTime::from_timestamp_millis)
        .map(|at| at.to_rfc3339_opts(SecondsFormat::Millis, true));
    json!({ "next_at": at })
}

/// Sends hints for one `serve`, remembering the last time the platform took.
#[derive(Debug)]
pub struct WakeReporter {
    target: WakeTarget,
    client: reqwest::Client,
    /// Whether a hint got through yet (so the first check always sends one).
    delivered: bool,
    /// The time of the last hint that got through.
    sent: Option<u64>,
}

impl WakeReporter {
    pub fn new(target: WakeTarget) -> Result<Self, BlokError> {
        let client = reqwest::Client::builder()
            .user_agent(concat!("blokctl/", env!("CARGO_PKG_VERSION")))
            .connect_timeout(WAKE_POST_TIMEOUT)
            .timeout(WAKE_POST_TIMEOUT)
            .build()
            .map_err(|e| BlokError::unexpected(e.to_string(), "cli.serve.wake"))?;
        Ok(Self {
            target,
            client,
            delivered: false,
            sent: None,
        })
    }

    /// Reads the next wake and sends it when it differs from the last one sent (always when
    /// `force`). Returns whether the platform holds the current time afterwards.
    pub async fn report(&mut self, store: &SqlStore, force: bool) -> bool {
        let next = match store.next_wake_ms().await {
            Ok(next) => next,
            Err(err) => {
                eprintln!(
                    "[blok] warn: wake hint skipped, next wake unread: {}",
                    err.message
                );
                return false;
            }
        };
        if !force && self.delivered && self.sent == next {
            return true;
        }
        match self.post(next).await {
            Ok(()) => {
                self.delivered = true;
                self.sent = next;
                true
            }
            Err(why) => {
                eprintln!(
                    "[blok] warn: wake hint to {} failed: {why}",
                    self.target.url
                );
                false
            }
        }
    }

    async fn post(&self, next_at_ms: Option<u64>) -> Result<(), String> {
        let res = self
            .client
            .post(&self.target.url)
            .bearer_auth(&self.target.token)
            .json(&hint_body(next_at_ms))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = res.status();
        if status.is_success() {
            return Ok(());
        }
        let body = res.text().await.unwrap_or_default();
        let body: String = body.chars().take(200).collect();
        Err(format!("HTTP {status}: {body}"))
    }

    /// The hint as the app goes idle after its drain: sent even when unchanged, with one retry.
    pub async fn report_idle(&mut self, store: &SqlStore) {
        if !self.report(store, true).await {
            tokio::time::sleep(Duration::from_secs(1)).await;
            self.report(store, true).await;
        }
    }
}

/// Checks the next wake every `every` until `shutdown`, then hands the reporter back for the
/// last hint after the drain.
pub fn spawn_wake_reporter(
    mut reporter: WakeReporter,
    store: Arc<SqlStore>,
    every: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<WakeReporter> {
    tokio::spawn(async move {
        loop {
            if *shutdown.borrow() {
                break;
            }
            rest().looking(reporter.report(&store, false)).await;
            tokio::select! {
                () = rest().pause(every) => {},
                _ = shutdown.changed() => break,
            }
        }
        reporter
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use axum::Router;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;

    use super::*;

    type Seen = Arc<Mutex<Vec<(String, Value)>>>;

    /// A platform stand-in on a free port: records each hint's bearer and body, answering
    /// `status` (shared, so a test can turn failures on and off).
    async fn platform(status: Arc<Mutex<StatusCode>>) -> (String, Seen) {
        let seen: Seen = Arc::default();
        let app = Router::new()
            .route(
                "/v1/wake-hints",
                post(
                    |State((seen, status)): State<(Seen, Arc<Mutex<StatusCode>>)>,
                     headers: HeaderMap,
                     body: axum::Json<Value>| async move {
                        let auth = headers
                            .get("authorization")
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or_default()
                            .to_owned();
                        seen.lock().unwrap().push((auth, body.0));
                        *status.lock().unwrap()
                    },
                ),
            )
            .with_state((Arc::clone(&seen), status));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await });
        (format!("http://{addr}/v1/wake-hints"), seen)
    }

    async fn delayed_job(store: &SqlStore, id: &str, run_after_ms: u64) {
        let sql = format!(
            "INSERT INTO blok_dispatch (id, queue, payload_json, status, attempts, created_at_ms,
             run_after_ms) VALUES ('{id}', 'q', '{{}}', 'pending', 0, 1, {run_after_ms})"
        );
        let statement = blok_engine::SqlStatement {
            sql,
            params: vec![],
            expect: None,
        };
        blok_engine::SqlGateway::run(store, &[statement])
            .await
            .unwrap();
    }

    #[test]
    fn the_target_needs_both_variables() {
        let some = |s: &str| Some(s.to_owned());
        assert_eq!(WakeTarget::from_vars(some("http://x"), None), None);
        assert_eq!(WakeTarget::from_vars(None, some("bkw_1")), None);
        assert_eq!(WakeTarget::from_vars(some(" "), some("bkw_1")), None);
        let target = WakeTarget::from_vars(some("http://x "), some("bkw_1")).unwrap();
        assert_eq!(
            (target.url.as_str(), target.token.as_str()),
            ("http://x", "bkw_1")
        );
        assert!(!format!("{target:?}").contains("bkw_1"));
    }

    #[test]
    fn a_hint_is_rfc3339_in_utc_or_null() {
        assert_eq!(
            hint_body(Some(1_797_861_900_000)),
            json!({ "next_at": "2026-12-21T14:05:00.000Z" })
        );
        assert_eq!(hint_body(None), json!({ "next_at": null }));
    }

    #[tokio::test]
    async fn hints_go_out_when_the_next_wake_changes_and_again_when_idle() {
        let status = Arc::new(Mutex::new(StatusCode::OK));
        let (url, seen) = platform(Arc::clone(&status)).await;
        let store = SqlStore::in_memory_sqlite().await.unwrap();
        let target = WakeTarget::from_vars(Some(url), Some("bkw_p.sig".to_owned())).unwrap();
        let mut reporter = WakeReporter::new(target).unwrap();

        // The first check always speaks (it clears a stale hint); an unchanged time does not.
        assert!(reporter.report(&store, false).await);
        assert!(reporter.report(&store, false).await);
        delayed_job(&store, "later", 1_797_861_900_000).await;
        assert!(reporter.report(&store, false).await);
        let bodies: Vec<Value> = seen.lock().unwrap().iter().map(|s| s.1.clone()).collect();
        assert_eq!(
            bodies,
            vec![
                json!({ "next_at": null }),
                json!({ "next_at": "2026-12-21T14:05:00.000Z" })
            ]
        );
        assert_eq!(seen.lock().unwrap()[0].0, "Bearer bkw_p.sig");

        // A refused hint is retried on the next check; going idle always sends.
        *status.lock().unwrap() = StatusCode::SERVICE_UNAVAILABLE;
        delayed_job(&store, "sooner", 1_797_861_000_000).await;
        assert!(!reporter.report(&store, false).await);
        *status.lock().unwrap() = StatusCode::OK;
        assert!(reporter.report(&store, false).await);
        reporter.report_idle(&store).await;
        let seen = seen.lock().unwrap();
        assert_eq!(seen.len(), 5);
        assert_eq!(seen[4].1, json!({ "next_at": "2026-12-21T13:50:00.000Z" }));
    }

    #[tokio::test]
    async fn an_unreachable_platform_never_breaks_the_reporter() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/v1/wake-hints", listener.local_addr().unwrap());
        drop(listener);
        let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
        let target = WakeTarget::from_vars(Some(url), Some("t".to_owned())).unwrap();
        let (tx, rx) = watch::channel(false);
        let task = spawn_wake_reporter(
            WakeReporter::new(target).unwrap(),
            Arc::clone(&store),
            Duration::from_millis(20),
            rx,
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
        tx.send(true).unwrap();
        let mut reporter = task.await.unwrap();
        assert!(!reporter.delivered);
        reporter.report_idle(&store).await;
    }
}
