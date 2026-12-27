//! `GET /__blok/api/v1/live?run=<id>` or `?workflow=<id>`: what happens, as it happens, as
//! server-sent events (BLOK-436). A run starts with all that is known of it and goes on with each
//! step; the database is read again only when the run stops, when news were lost, and every
//! [`AGAIN`], for a step whose process died without a word.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use blok_engine::studio_access::Permission;
use blok_engine::{LiveCursor, LiveNews, LiveState, Numbered, live};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};
use tokio::time::{Instant, sleep_until};
use tokio_stream::wrappers::ReceiverStream;

use super::run;
use crate::realtime::live::closed;
use crate::studio_api::StudioState;
use crate::studio_api::access::{Caller, without_data};

/// A replica that hears of the watch only now may have told nothing of what just happened.
const SETTLE: Duration = Duration::from_secs(1);
/// How often a run is read again, and the watch renewed.
const AGAIN: Duration = Duration::from_secs(15);
/// The same, in a process no news reach: Studio's own, on SQLite.
const AGAIN_DEAF: Duration = Duration::from_secs(1);
/// One request lasts this long; the browser then comes back from where it was.
const LONGEST: Duration = Duration::from_secs(600);
/// A run is stored a moment after its last news.
const STORED: [u64; 5] = [0, 50, 150, 400, 1_000];

#[derive(Debug, Deserialize)]
pub(super) struct Ask {
    run: Option<String>,
    workflow: Option<String>,
    /// The last event's id, for a client that cannot send `Last-Event-ID`.
    after: Option<String>,
}

pub(super) async fn follow(
    State(state): State<StudioState>,
    Query(ask): Query<Ask>,
    caller: Option<Extension<Caller>>,
    headers: HeaderMap,
) -> Response {
    let refuse = |status, error, message: String| {
        let body = json!({ "error": error, "message": message });
        (status, Json(body)).into_response()
    };
    let what = match (ask.run, ask.workflow) {
        (Some(run), None) => What::Run(run),
        (None, Some(id)) if state.workflows.iter().any(|(known, _)| *known == id) => {
            What::Workflow(id)
        }
        (None, Some(id)) => {
            let message = format!("No workflow \"{id}\" is loaded.");
            return refuse(StatusCode::NOT_FOUND, "workflow_not_found", message);
        }
        _ => {
            let message = "Name one: ?run=<id> or ?workflow=<id>.".to_owned();
            return refuse(StatusCode::BAD_REQUEST, "invalid_request", message);
        }
    };
    let last = headers.get("last-event-id").and_then(|v| v.to_str().ok());
    let cursor = last.or(ask.after.as_deref()).and_then(LiveCursor::parse);
    let (out, events) = mpsc::channel(64);
    let follower = Follower {
        state,
        what,
        out,
        cursor: LiveCursor::default(),
        shown: None,
        hides: caller.is_some_and(|Extension(c)| !c.may(Permission::SeeValues)),
    };
    tokio::spawn(follower.follow(cursor));
    let ping = KeepAlive::new().interval(AGAIN).text("ping");
    Sse::new(ReceiverStream::new(events))
        .keep_alive(ping)
        .into_response()
}

enum What {
    Run(String),
    Workflow(String),
}

impl What {
    fn topic(&self) -> String {
        match self {
            Self::Run(id) => format!("run:{id}"),
            Self::Workflow(id) => format!("workflow:{id}"),
        }
    }
}

struct Follower {
    state: StudioState,
    what: What,
    out: mpsc::Sender<Result<Event, Infallible>>,
    cursor: LiveCursor,
    /// The run as last sent whole.
    shown: Option<Value>,
    /// Who follows may not see the data.
    hides: bool,
}

/// The stream is over: its run ended, or nobody reads it.
struct Over;

impl Follower {
    async fn follow(mut self, cursor: Option<LiveCursor>) {
        let _over = self.until_over(cursor).await;
    }

    async fn until_over(&mut self, cursor: Option<LiveCursor>) -> Result<(), Over> {
        let topic = self.what.topic();
        live().watch(&topic);
        let mut inbox = self.start(cursor).await?;
        let mut closing = self.state.realtime_hub.closing();
        let end = Instant::now() + LONGEST;
        let mut look = Instant::now() + SETTLE;
        let deaf = self.state.apart.as_ref().is_some_and(|a| !a.hears);
        let again = if deaf { AGAIN_DEAF } else { AGAIN };
        loop {
            let heard = tokio::select! {
                () = closed(&mut closing) => return Ok(()),
                () = self.out.closed() => return Ok(()),
                () = sleep_until(end) => return Ok(()),
                () = sleep_until(look) => None,
                heard = inbox.recv() => Some(heard),
            };
            match heard {
                None => {
                    look = Instant::now() + again;
                    live().watch(&topic);
                    if deaf && matches!(self.what, What::Workflow(_)) {
                        self.lost(false).await?;
                    }
                    self.show().await?;
                }
                Some(Ok(news)) => self.hear(&news).await?,
                Some(Err(broadcast::error::RecvError::Lagged(_))) => {
                    inbox = self.start(None).await?;
                }
                Some(Err(broadcast::error::RecvError::Closed)) => return Ok(()),
            }
        }
    }

    /// Goes on from `cursor`, or from the run as it is now.
    async fn start(
        &mut self,
        cursor: Option<LiveCursor>,
    ) -> Result<broadcast::Receiver<Arc<Numbered>>, Over> {
        let first = cursor.is_none();
        let listening = live().listen(&self.what.topic(), cursor.clone());
        if let (Some(missed), Some(cursor)) = (listening.missed, cursor) {
            self.cursor = cursor;
            for news in missed {
                self.hear(&news).await?;
            }
        } else {
            self.cursor = listening.cursor;
            self.lost(first).await?;
        }
        Ok(listening.inbox)
    }

    async fn hear(&mut self, numbered: &Numbered) -> Result<(), Over> {
        let whole = self.cursor.take(numbered);
        let news = &numbered.news;
        if self.is_mine(news) {
            let name = if news.path.is_some() { "step" } else { "state" };
            self.send(name, &json!(news)).await?;
        }
        if !whole {
            return self.lost(false).await;
        }
        let stopped = news.path.is_none() && news.state != LiveState::Running;
        if stopped && self.is_mine(news) {
            self.stopped().await?;
        }
        Ok(())
    }

    fn is_mine(&self, news: &LiveNews) -> bool {
        match &self.what {
            What::Run(id) => news.run_id == *id,
            What::Workflow(id) => news.workflow == *id,
        }
    }

    /// News are missing: the run is sent whole, and who follows a workflow reads its runs again.
    async fn lost(&mut self, first: bool) -> Result<(), Over> {
        match &self.what {
            What::Workflow(_) if first => self.send("open", &json!({})).await,
            What::Workflow(_) => self.send("reset", &json!({})).await,
            What::Run(_) => {
                self.shown = None;
                if self.show().await? {
                    return Ok(());
                }
                let why = "The run is kept once it ends, or never began.";
                self.send("unknown", &json!({ "message": why })).await
            }
        }
    }

    /// The run stopped: its last word may reach the store a moment later.
    async fn stopped(&mut self) -> Result<(), Over> {
        for wait in STORED {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            self.show().await?;
            let status = self.shown.as_ref().map(|run| &run["run"]["status"]);
            if status.is_some_and(|status| status != "running") {
                break;
            }
        }
        Ok(())
    }

    /// Sends the run whole when it changed since the last time; false when none is kept. Once it
    /// ended, the stream is over.
    async fn show(&mut self) -> Result<bool, Over> {
        let What::Run(id) = &self.what else {
            return Ok(true);
        };
        // A read that fails is tried again at the next look.
        let Some(run) = run::read(&self.state, id).await.unwrap_or_default() else {
            return Ok(false);
        };
        let ended = run["run"]["endedAtMs"].is_number();
        if self.shown.as_ref() != Some(&run) {
            if self.hides {
                let mut run = run.clone();
                without_data(&mut run);
                self.send("run", &run).await?;
            } else {
                self.send("run", &run).await?;
            }
            self.shown = Some(run);
        }
        if ended {
            self.send("end", &json!({})).await?;
            return Err(Over);
        }
        Ok(true)
    }

    async fn send(&self, name: &str, data: &Value) -> Result<(), Over> {
        let event = Event::default()
            .event(name)
            .id(self.cursor.to_string())
            .data(data.to_string());
        self.out.send(Ok(event)).await.map_err(|_| Over)
    }
}
