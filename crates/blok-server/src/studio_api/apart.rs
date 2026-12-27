//! Studio in a process of its own (`blokctl studio serve`, BLOK-453). It reads the app's database
//! by itself and leaves in it what only the app can do; a process of the app that runs workers
//! takes the ask and answers it as `serve --studio` would ([`AskDesk`]). The app gets no route for
//! it, and an ask outlives both processes.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{MatchedPath, Request};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use blok_domain::{BlokError, Principal};
use blok_engine::Clock;
use blok_engine::studio_access::{StudioAccess, StudioAct};
use blok_engine::studio_asks::{
    ASK_GOOD_FOR_MS, ASK_TRIES, AppHere, AskState, StudioAnswer, StudioAsk, StudioAsks,
};
use tokio::time::Instant;
use tower::ServiceExt;

use super::access::{Again, refuse, rule};
use super::fleet::OF_ITSELF;
use super::{StudioState, observability, studio_router};

/// The body axum takes when a route says nothing.
const BODY_MAX: usize = 2 * 1024 * 1024;
/// How long whoever clicked waits for the app to take the ask, and then to answer.
const TAKEN_WITHIN: Duration = Duration::from_secs(15);
const ANSWERED_WITHIN: Duration = Duration::from_secs(60);
const LOOKS_EVERY: Duration = Duration::from_millis(100);

/// The app, for a Studio that is not in its process.
pub struct Apart {
    asks: Arc<dyn StudioAsks>,
    clock: Arc<dyn Clock>,
    /// The app's own address, to wake one that sleeps when nobody visits it.
    app_url: Option<String>,
    http: Option<reqwest::Client>,
    /// Whether news of a run reach this process as they happen (on Postgres).
    pub(crate) hears: bool,
}

impl std::fmt::Debug for Apart {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Apart")
            .field("app_url", &self.app_url)
            .finish_non_exhaustive()
    }
}

/// Whether there is an app to act.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum App {
    Works,
    /// It runs, without `--workers`.
    NoWorkers,
    Away,
}

impl App {
    /// What Studio says next to a button that is off.
    pub(crate) fn why_not(self) -> Option<&'static str> {
        match self {
            Self::Works => None,
            Self::NoWorkers => Some("no_workers"),
            Self::Away => Some("app_away"),
        }
    }
}

/// What whoever clicked is told, and whether that is how the action ended: when it is not, the app
/// writes the end in the record.
type Told = (Response, bool);

impl Apart {
    #[must_use]
    pub fn new(
        asks: Arc<dyn StudioAsks>,
        clock: Arc<dyn Clock>,
        app_url: Option<String>,
        hears: bool,
    ) -> Self {
        Self {
            asks,
            clock,
            app_url: app_url.map(|url| url.trim_end_matches('/').to_owned()),
            // Where an app sends it to is of the app's choosing, and may be a neighbour of ours.
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .ok(),
            hears,
        }
    }

    pub(crate) async fn app(&self) -> Result<App, BlokError> {
        let apps = self.asks.apps(self.clock.now_ms()).await?;
        Ok(if apps.iter().any(|app| app.workers) {
            App::Works
        } else if !apps.is_empty() {
            App::NoWorkers
        } else if self.app_url.is_some() {
            // It may be asleep, and the ask wakes it.
            App::Works
        } else {
            App::Away
        })
    }

    /// Leaves `req` for the app and waits for its answer.
    pub(crate) async fn ask_the_app(&self, act: &StudioAct, again: Again, req: Request) -> Told {
        match self.app().await {
            Ok(App::Works) => {}
            Ok(App::NoWorkers) => {
                let message = "The app runs without --workers, so nobody does what Studio asks. Nothing was done.";
                return (
                    refuse(StatusCode::SERVICE_UNAVAILABLE, "no_workers", message),
                    true,
                );
            }
            Ok(App::Away) => {
                let message = "No process of the app is running. Nothing was done.";
                return (
                    refuse(StatusCode::SERVICE_UNAVAILABLE, "app_away", message),
                    true,
                );
            }
            Err(err) => return (not_left(&err), true),
        }
        let ask = match ask_of(act, again, req).await {
            Ok(ask) => ask,
            Err(answer) => return (answer, true),
        };
        if let Err(err) = self.asks.add_ask(&ask).await {
            return (not_left(&err), true);
        }
        self.wake_the_app();
        self.answer_to(&ask.id).await
    }

    /// A request of any kind wakes an app that sleeps at zero, and a database it left alone.
    fn wake_the_app(&self) {
        if let (Some(url), Some(http)) = (&self.app_url, &self.http) {
            let asked = http.get(format!("{url}/ready"));
            let asked = asked.timeout(ANSWERED_WITHIN).send();
            tokio::spawn(async move {
                if let Err(err) = asked.await {
                    eprintln!("[blok-studio] the app did not answer at its address: {err}");
                }
            });
        }
    }

    async fn answer_to(&self, id: &str) -> Told {
        let asked = Instant::now();
        let mut taken = None;
        loop {
            match self.asks.ask_state(id).await {
                Ok(AskState::Answered(answer)) => {
                    // Retention drops it later when this fails.
                    let _ = self.asks.forget_ask(id).await;
                    return (shown(answer), true);
                }
                Ok(AskState::Waiting) if asked.elapsed() < TAKEN_WITHIN => {}
                Ok(AskState::Waiting) => {
                    if self.asks.take_back_ask(id).await.unwrap_or(false) {
                        let message =
                            "The app did not take the action in 15 seconds. Nothing was done.";
                        return (late("app_did_not_answer", message), true);
                    }
                }
                Ok(AskState::Taken) => {
                    let since = *taken.get_or_insert_with(Instant::now);
                    if since.elapsed() > ANSWERED_WITHIN {
                        let message = "The app is still doing it, and will finish. The record of actions says how it ended.";
                        return (late("still_working", message), false);
                    }
                }
                Ok(AskState::Gone) => {
                    let message = "The app was away for too long. Nothing was done.";
                    return (late("app_did_not_answer", message), true);
                }
                Err(err) if asked.elapsed() > ANSWERED_WITHIN => {
                    eprintln!("[blok-studio] an answer could not be read: {}", err.message);
                    let message =
                        "Studio lost its database. The record of actions says how it ended.";
                    return (late("outcome_unknown", message), false);
                }
                Err(_) => tokio::time::sleep(LOOKS_EVERY * 5).await,
            }
            tokio::time::sleep(LOOKS_EVERY).await;
        }
    }
}

/// `req` as a row.
async fn ask_of(act: &StudioAct, again: Again, req: Request) -> Result<StudioAsk, Response> {
    let (parts, body) = req.into_parts();
    let body = to_bytes(body, BODY_MAX).await.map_err(|_| {
        let message = "The body is over 2 MiB, or did not arrive whole.";
        refuse(StatusCode::PAYLOAD_TOO_LARGE, "body_too_large", message)
    })?;
    let body = String::from_utf8(body.to_vec()).map_err(|_| {
        let message = "The body is not a text.";
        refuse(StatusCode::BAD_REQUEST, "invalid_request", message)
    })?;
    let path = parts.uri.path_and_query();
    Ok(StudioAsk {
        id: act.id.clone(),
        at_ms: act.at_ms,
        until_ms: act.at_ms + ASK_GOOD_FOR_MS,
        who: act.who.clone(),
        method: parts.method.to_string(),
        uri: path.map_or_else(|| parts.uri.path().to_owned(), ToString::to_string),
        idempotency_key: key_sent(&parts.headers)
            .or_else(|| (again == Again::SameWithKey).then(|| act.id.clone())),
        body,
        again: again != Again::Never,
        for_app: None,
        tries: 0,
    })
}

fn key_sent(headers: &HeaderMap) -> Option<String> {
    let key = headers.get("idempotency-key")?.to_str().ok()?;
    Some(key.to_owned())
}

fn late(error: &str, message: &str) -> Response {
    refuse(StatusCode::GATEWAY_TIMEOUT, error, message)
}

fn not_left(err: &BlokError) -> Response {
    eprintln!(
        "[blok-studio] an action was not left for the app: {}",
        err.message
    );
    let message = "Studio could not reach its database. Nothing was done.";
    refuse(
        StatusCode::SERVICE_UNAVAILABLE,
        "access_unavailable",
        message,
    )
}

fn shown(answer: StudioAnswer) -> Response {
    let status = StatusCode::from_u16(answer.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let kind = [(header::CONTENT_TYPE, answer.content_type)];
    (status, kind, answer.body).into_response()
}

/// Only what a Studio may leave in the database, whoever wrote the row.
async fn only_asks(req: Request, next: Next) -> Response {
    let matched = req.extensions().get::<MatchedPath>();
    let path = matched.map(|m| m.as_str().to_owned()).unwrap_or_default();
    let rule = rule(req.method().as_str(), &path);
    let of_itself = req.method() == Method::GET && OF_ITSELF.contains(&path.as_str());
    if of_itself || rule.is_some_and(|rule| rule.in_app.is_some()) {
        return next.run(req).await;
    }
    let message = "The app does not do this for Studio.";
    refuse(StatusCode::FORBIDDEN, "forbidden", message)
}

/// The app's side: takes the asks and answers each with its own Studio routes, which no port serves.
pub struct AskDesk {
    router: Router,
    asks: Arc<dyn StudioAsks>,
    record: Arc<dyn StudioAccess>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for AskDesk {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AskDesk").finish_non_exhaustive()
    }
}

impl AskDesk {
    pub(crate) fn new(
        state: StudioState,
        asks: Arc<dyn StudioAsks>,
        record: Arc<dyn StudioAccess>,
    ) -> Self {
        let clock = Arc::clone(&state.clock);
        // Studio asked who it was, and what they may do, before it wrote the ask.
        let state = StudioState {
            require_auth: false,
            access: None,
            apart: None,
            fleet: None,
            ..state
        };
        let itself = observability::of_itself().with_state(state.clone());
        Self {
            router: studio_router(state)
                .merge(itself)
                .route_layer(middleware::from_fn(only_asks)),
            asks,
            record,
            clock,
        }
    }

    #[must_use]
    pub fn asks(&self) -> &Arc<dyn StudioAsks> {
        &self.asks
    }

    /// The next ask for `app`, if there is one. The ones nobody took in time end here, and the
    /// record says that nothing was done.
    pub async fn take(&self, app: &AppHere) -> Result<Option<StudioAsk>, BlokError> {
        if !self.asks.any_ask().await? {
            return Ok(None);
        }
        let now = self.clock.now_ms();
        for late in self.asks.drop_late_asks(now).await? {
            let nobody = StatusCode::GATEWAY_TIMEOUT.as_u16();
            self.record.end_act(&late, nobody).await?;
        }
        self.asks.take_ask(app, now).await
    }

    /// Does `ask`, says how it ended in the record, and leaves the answer.
    pub async fn answer(&self, instance: &str, ask: StudioAsk) -> Result<(), BlokError> {
        let id = ask.id.clone();
        let answer = if ask.tries > ASK_TRIES || (ask.tries > 1 && !ask.again) {
            let message = "The app stopped while it did this, so nobody knows whether it was done. Look before you ask again.";
            said(refuse(StatusCode::BAD_GATEWAY, "outcome_unknown", message)).await
        } else {
            self.done(ask).await
        };
        if self.asks.answer_ask(&id, instance, &answer).await? {
            self.record.end_act(&id, answer.status).await?;
        }
        Ok(())
    }

    async fn done(&self, ask: StudioAsk) -> StudioAnswer {
        let mut req = Request::builder()
            .method(ask.method.as_str())
            .uri(&ask.uri)
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(key) = &ask.idempotency_key {
            req = req.header("idempotency-key", key);
        }
        let Ok(mut req) = req.body(Body::from(ask.body)) else {
            let message = "The action has an address the app cannot read.";
            return said(refuse(StatusCode::BAD_REQUEST, "invalid_request", message)).await;
        };
        // Who did it, for the handlers that say so on the run.
        req.extensions_mut().insert(Principal {
            subject: ask.who,
            tenant_id: None,
            roles: Vec::new(),
            scopes: Vec::new(),
            claims: BTreeMap::new(),
        });
        match self.router.clone().oneshot(req).await {
            Ok(answer) => said(answer).await,
            Err(never) => match never {},
        }
    }
}

async fn said(answer: Response) -> StudioAnswer {
    let status = answer.status().as_u16();
    let kind = answer.headers().get(header::CONTENT_TYPE);
    let content_type = kind.and_then(|v| v.to_str().ok()).unwrap_or_default();
    let content_type = content_type.to_owned();
    let body = to_bytes(answer.into_body(), usize::MAX).await;
    let body = body.unwrap_or_default();
    StudioAnswer {
        status,
        content_type,
        body: String::from_utf8_lossy(&body).into_owned(),
    }
}
