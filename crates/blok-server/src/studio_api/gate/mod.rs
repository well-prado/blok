//! One Studio for every project of a panel (`blokctl studio serve --tickets`, BLOK-547). Each
//! project is under its own address, `/<project id>/`, and opens only with a ticket the panel gave
//! to a person who may see it. A session reaches the one project its ticket was of; what it may do
//! there, the guard of the Studio's API holds as it does for a key.

mod lines;
mod panel;
mod room;
mod sessions;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Json, Router};
use blok_domain::BlokError;
use blok_engine::Clock;
use blok_engine::releases::TOO_LARGE;
use blok_engine::studio_access::{StudioAct, random_hex};
use futures::StreamExt as _;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::OwnedSemaphorePermit;
use tower::ServiceExt as _;

pub use self::lines::PanelLine;
pub(crate) use self::lines::PanelLines;
use self::panel::NoGrant;
pub use self::panel::{GitToken, Grant, GrantedGit, Panel};
pub use self::room::Room;
use self::room::Turn;
use self::sessions::{NotOpened, Revoked, Session, Sessions, hash_of};
pub use self::sessions::{OpensProjects, ProjectStudio};
use super::access::sign_in::is_this_machine;
use super::access::{Caller, as_http_request, came_from, refuse};
use super::screens::{HOME, Screens, framed_by};
use super::v1::{CheckRoom, KeptByBrowser};

const API: &str = "/__blok/api/v1";
const PUBLISH: &str = "/__blok/api/v1/publish";
/// The routes take no more than this.
const BODY_MOST: u64 = 2 * 1024 * 1024;
/// The routes that work on the project's repository.
const EDITS: [&str; 7] = [
    "/files", "/drafts", "/changes", "/layout", "/tests", "/publish", "/check",
];
const ASK: &str = "/__blok/api/v1/ask";
const LIVE: &str = "/__blok/api/v1/live";
const SESSION: &str = "/__blok/api/v1/session";
const TICKET_BODY_MAX: usize = 4096;
const REVOKE: &str = "/revoke";
/// Why a project whose app wrote no release yet does not open.
pub const NOT_PUBLISHED: &str = "studio_not_published";
const REVOKE_BODY_MAX: usize = 1024 * 1024;
/// The store's error for a statement that answered too much.
const TOO_MUCH: &str = "answer_too_large";
/// What a byte of a request's body may take once read.
const EACH_BYTE_SENT: u64 = 64;
/// What a check takes besides the app's workflows.
const A_CHECK: u64 = 16 * 1024 * 1024;
const ERROR_MAX: usize = 64 * 1024;
/// The most the work of a request holds its turn for, whatever it waits for. Each statement and each
/// call to a Git server has a limit of its own; this one is for what adds up.
const A_LOOK_ENDS: Duration = Duration::from_mins(1);
const AN_EDIT_ENDS: Duration = Duration::from_mins(5);
/// What an answer of the API may do when a browser is made to show it as a page: nothing. Values of
/// a run are somebody's, and every project here has the same origin.
const ANSWER_POLICY: &str = "default-src 'none'; frame-ancestors 'none'; sandbox";

/// The door of every project's Studio.
pub struct Gate {
    panel: Arc<Panel>,
    screens: Screens,
    policy: HeaderValue,
    clock: Arc<dyn Clock>,
    sessions: Arc<Sessions>,
}

impl std::fmt::Debug for Gate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Gate")
            .field("panel", &self.panel)
            .finish_non_exhaustive()
    }
}

impl Gate {
    /// `room`: the memory of the process, which `opener` shares.
    pub fn new(
        panel: Panel,
        screens: Screens,
        opener: Arc<dyn OpensProjects>,
        clock: Arc<dyn Clock>,
        room: Arc<Room>,
    ) -> Result<Arc<Self>, BlokError> {
        let policy = framed_by(panel.origin())
            .map_err(|_| BlokError::unexpected("The panel's address is no header.", "studio"))?;
        Ok(Arc::new(Self {
            panel: Arc::new(panel),
            screens,
            policy,
            clock,
            sessions: Arc::new(Sessions::new(opener, room)),
        }))
    }

    pub fn router(self: &Arc<Self>) -> Router {
        Router::new().fallback(answer).with_state(Arc::clone(self))
    }

    /// Ends every live view, so the process can close.
    pub fn close(&self) {
        self.sessions.close();
    }
}

async fn answer(State(gate): State<Arc<Gate>>, req: Request) -> Response {
    let mut answer = route(&gate, req).await;
    let headers = answer.headers_mut();
    let fixed = [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CONTENT_SECURITY_POLICY, ANSWER_POLICY),
        (header::CACHE_CONTROL, "no-store"),
    ];
    for (name, value) in fixed {
        headers
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    }
    answer
}

async fn route(gate: &Arc<Gate>, req: Request) -> Response {
    let path = req.uri().path().to_owned();
    if matches!(path.as_str(), "/health" | "/ready") {
        return Json(json!({ "status": "ok" })).into_response();
    }
    if path == REVOKE && req.method() == Method::POST {
        return gate.revoke(req).await;
    }
    // The files of the page hold nothing of a project, and are the same for all.
    if path.starts_with(&format!("{HOME}/assets/")) {
        return gate.screen(&path, req.headers()).await;
    }
    let Some((project, rest)) = project_of(&path) else {
        let message = "Open the Studio from its project, in the panel.";
        return refuse(StatusCode::NOT_FOUND, "no_project", message);
    };
    if rest.is_empty() || rest == "/" {
        return Redirect::temporary(&format!("/{project}{HOME}/")).into_response();
    }
    if rest == HOME || rest.starts_with(&format!("{HOME}/")) {
        return gate.screen(rest, req.headers()).await;
    }
    if !rest.starts_with("/__blok/api/") {
        return refuse(StatusCode::NOT_FOUND, "not_found", "There is nothing here.");
    }
    if blok_http::cross_site(&as_http_request(&req)) {
        let message = "A page on another site sent this request.";
        return refuse(StatusCode::FORBIDDEN, "cross_origin_request", message);
    }
    if rest == SESSION {
        return match *req.method() {
            Method::POST => gate.sign_in(project, req).await,
            Method::DELETE => gate.sign_out(project, req.headers()),
            _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
        };
    }
    match gate.session(project, req.headers()) {
        Some(session) => in_turn(gate, &session, rest, req).await,
        None if rest == API && req.method() == Method::GET => {
            let panel = gate.panel.origin();
            let first =
                json!({ "api": 1, "signIn": true, "signedIn": false, "ticketsFrom": panel });
            Json(first).into_response()
        }
        None => {
            let message = "This session ended. Ask the panel for another ticket.";
            refuse(StatusCode::UNAUTHORIZED, "unauthenticated", message)
        }
    }
}

/// The answer of a project's own Studio, once there is room for it.
async fn in_turn(gate: &Gate, session: &Arc<Session>, rest: &str, req: Request) -> Response {
    let lines = gate.lines(session, &session.project_id);
    // A live view stays, and reads a little at a time.
    if rest == LIVE {
        return inside(session, lines, rest, req, gate.clock.now_ms()).await;
    }
    let of = |route: &str| {
        let path = rest.strip_prefix(API).unwrap_or_default();
        path.strip_prefix(route)
            .is_some_and(|more| more.is_empty() || more.starts_with('/'))
    };
    // What works on the repository goes one after the other: what waits for that takes no more
    // places than a project has.
    let edits = EDITS.iter().any(|route| of(route));
    let reads = req.method() == Method::GET || edits;
    let reads = reads.then_some(&session.project.reads);
    // A check has the app's workflows once more, with what changed among them.
    let checks = (of("/check") || rest == PUBLISH).then_some(session.project.studio.weight);
    let more = checks.unwrap_or_default() + sent(&req).saturating_mul(EACH_BYTE_SENT);
    let Some(turn) = (gate.sessions.room)
        .turn(&session.person, reads, more)
        .await
    else {
        let message = "The Studio is busy. Try again in a moment.";
        return refuse(StatusCode::SERVICE_UNAVAILABLE, "studio_busy", message);
    };
    if rest == ASK {
        // Its turn told that there was room. A model takes minutes, in which the others are not to
        // wait: each of its checks waits for its own room.
        let slot = turn.only_the_slot();
        let mut req = req;
        req.extensions_mut().insert(CheckRoom {
            room: Arc::clone(&gate.sessions.room),
            bytes: A_CHECK + session.project.studio.weight,
        });
        let answer = inside(session, lines, rest, req, gate.clock.now_ms()).await;
        return until_it_is_sent(while_somebody_is_in(answer, session), slot);
    }
    let (session, rest, now) = (Arc::clone(session), rest.to_owned(), gate.clock.now_ms());
    let ends = if edits { AN_EDIT_ENDS } else { A_LOOK_ENDS };
    let work = async move { inside(&session, lines, &rest, req, now).await };
    match to_its_end(work, turn, ends).await {
        Some((answer, _)) if is_live(&answer) => answer,
        Some((answer, slot)) => until_it_is_sent(answer, slot),
        None => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}

/// Does `work`, which holds its `turn` until it is over, and not only until the browser closes the
/// request (BLOK-716): what it began in a thread goes on, and takes memory, all the same. It is given
/// up after `ends`, or one that waits for nothing would keep everybody out.
async fn to_its_end(
    work: impl Future<Output = Response> + Send + 'static,
    turn: Turn,
    ends: Duration,
) -> Option<(Response, OwnedSemaphorePermit)> {
    let done = tokio::spawn(async move {
        let answer = tokio::time::timeout(ends, work).await;
        let answer = answer.unwrap_or_else(|_| {
            let message = "This took too long, and was given up. Try again in a moment.";
            refuse(StatusCode::GATEWAY_TIMEOUT, "took_too_long", message)
        });
        (answer, turn.only_the_slot())
    });
    done.await.ok()
}

/// How much of a body `req` brings, at most.
fn sent(req: &Request) -> u64 {
    use axum::body::HttpBody as _;
    let size = req.body().size_hint();
    size.upper().unwrap_or(BODY_MOST).min(BODY_MOST)
}

/// The project of an address, and what comes after it.
fn project_of(path: &str) -> Option<(&str, &str)> {
    let path = path.strip_prefix('/')?;
    let end = path.find('/').unwrap_or(path.len());
    let (project, rest) = path.split_at(end);
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    let named = (1..=64).contains(&project.len()) && project.chars().all(plain);
    (named && project != "__blok").then_some((project, rest))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SignIn {
    ticket: String,
}

impl Gate {
    async fn screen(&self, path: &str, headers: &HeaderMap) -> Response {
        self.screens.answer(path, headers, &self.policy).await
    }

    fn session(&self, project: &str, headers: &HeaderMap) -> Option<Arc<Session>> {
        let kept = kept_as(project, headers)?;
        self.sessions.of(&kept, self.clock.now_ms())
    }

    /// The session this browser has until now, and what it is kept as.
    fn was(&self, project: &str, headers: &HeaderMap) -> Option<(String, Arc<Session>)> {
        let kept = kept_as(project, headers)?;
        let session = self.sessions.of(&kept, self.clock.now_ms())?;
        Some((kept, session))
    }

    /// The app's log lines for whoever `session` is of, where the panel keeps them.
    fn lines(&self, session: &Session, project: &str) -> Option<PanelLines> {
        Some(PanelLines {
            pass: session.logs.clone()?,
            panel: Arc::clone(&self.panel),
            opener: Arc::clone(&self.sessions.opener),
            project: project.to_owned(),
        })
    }

    /// The panel took somebody out of a project, or gave them another role.
    async fn revoke(&self, req: Request) -> Response {
        if !self.panel.sent(req.headers()) {
            let message = "Only the panel ends the sessions of somebody else.";
            return refuse(StatusCode::UNAUTHORIZED, "unauthenticated", message);
        }
        let body = axum::body::to_bytes(req.into_body(), REVOKE_BODY_MAX).await;
        let who: Option<Revoked> = body.ok().and_then(|b| serde_json::from_slice(&b).ok());
        let Some(who) = who.filter(|who| !who.person.is_empty()) else {
            let message = "Send {\"user_id\": \"..\", \"project_ids\": [\"..\"]}.";
            return refuse(StatusCode::BAD_REQUEST, "invalid_request", message);
        };
        let ended = self.sessions.revoke(who, self.clock.now_ms());
        Json(json!({ "ended": ended })).into_response()
    }

    async fn sign_in(&self, project: &str, req: Request) -> Response {
        let (from, now) = (came_from(&req), self.clock.now_ms());
        let seen = self.sessions.taken_out();
        if let Some(wait_ms) = self.sessions.waits(&from, now) {
            let message = "Too many tickets that open nothing came from this address.";
            let mut answer = refuse(StatusCode::TOO_MANY_REQUESTS, "rate_limited", message);
            let seconds = wait_ms.div_ceil(1000).max(1);
            answer
                .headers_mut()
                .insert(header::RETRY_AFTER, seconds.into());
            return answer;
        }
        let was = self.was(project, req.headers());
        let plain = is_this_machine(req.headers());
        let body = axum::body::to_bytes(req.into_body(), TICKET_BODY_MAX).await;
        let asked = body
            .ok()
            .and_then(|body| serde_json::from_slice(&body).ok());
        let Some(SignIn { ticket }) = asked else {
            let message = "Send {\"ticket\": \"..\"}.";
            return refuse(StatusCode::BAD_REQUEST, "invalid_request", message);
        };
        let grant = match self.panel.redeem(&ticket, project).await {
            Ok(grant) => grant,
            Err(why) => {
                if why == NoGrant::Ticket {
                    self.sessions.failed(&from);
                }
                return no_grant(why, project);
            }
        };
        self.enter(grant, was, (seen, plain)).await
    }

    async fn enter(
        &self,
        grant: Grant,
        was: Option<(String, Arc<Session>)>,
        (seen, plain): (u64, bool),
    ) -> Response {
        let project = match self.sessions.project(&grant).await {
            Ok(project) => project,
            Err(err) => return did_not_open(&grant.project, &err),
        };
        let now = self.clock.now_ms();
        let caller = Caller {
            who: grant.who,
            can: grant.can,
            key: None,
            until_ms: Some(grant.ends_at_ms),
        };
        // A page that stays open brings a new ticket every few minutes: that is not somebody coming in.
        let same = was.as_ref().map(|(_, was)| was);
        let same = same.filter(|was| was.person == grant.person);
        if same.is_none()
            && let Err(err) = came_in(&project.studio, &caller, now).await
        {
            return did_not_open(&grant.project, &err);
        }
        let Ok(id) = random_hex() else {
            return refuse(
                StatusCode::INTERNAL_SERVER_ERROR,
                "no_random",
                "No session could be made.",
            );
        };
        // Somebody whose role changed is not to go on seeing what the older one let them.
        let same = same.filter(|was| was.caller.can == caller.can);
        let alive = same.map(|was| Arc::clone(&was.alive));
        let stays = alive.is_some();
        let session = Session {
            project_id: grant.project.clone(),
            project,
            caller,
            person: grant.person,
            alive: alive.unwrap_or_default(),
            logs: grant.logs.map(Into::into),
            ends_at_ms: grant.ends_at_ms,
        };
        let kept = hash_of([grant.project.as_str(), &id]);
        if let Err(why) = self.sessions.add(kept, session, (seen, now)) {
            return not_opened(why, &grant.project);
        }
        if let Some((was, _)) = was {
            self.sessions.replaced(was, stays);
        }
        let seconds = grant.ends_at_ms.saturating_sub(now) / 1000;
        with_cookie(&grant.project, &id, seconds, plain)
    }

    fn sign_out(&self, project: &str, headers: &HeaderMap) -> Response {
        if let Some(kept) = kept_as(project, headers) {
            self.sessions.end(&kept);
        }
        with_cookie(project, "", 0, is_this_machine(headers))
    }
}

/// Writes in the project's own record that somebody came in.
async fn came_in(studio: &ProjectStudio, caller: &Caller, now_ms: u64) -> Result<(), BlokError> {
    let act = StudioAct {
        id: random_hex()?,
        at_ms: now_ms,
        who: caller.who.clone(),
        key_id: None,
        action: format!("POST {SESSION}"),
        target: SESSION.to_owned(),
        status: Some(StatusCode::NO_CONTENT.as_u16()),
    };
    studio.record.begin_act(&act).await
}

/// The request as the project's own Studio gets it: without the project's id, and with nothing of
/// what signs in here.
async fn inside(
    session: &Arc<Session>,
    lines: Option<PanelLines>,
    rest: &str,
    req: Request,
    now_ms: u64,
) -> Response {
    let (mut parts, body) = req.into_parts();
    let path = match parts.uri.query() {
        Some(query) => format!("{rest}?{query}"),
        None => rest.to_owned(),
    };
    let Ok(uri) = path.parse::<Uri>() else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let peer = parts.extensions.remove::<ConnectInfo<SocketAddr>>();
    let checks = parts.extensions.remove::<CheckRoom>();
    let kept = KeptByBrowser::of(&session.person, &parts.headers);
    let mut inner = Request::new(body);
    *inner.method_mut() = parts.method;
    *inner.uri_mut() = uri;
    parts.headers.remove(header::COOKIE);
    parts.headers.remove(header::AUTHORIZATION);
    parts
        .headers
        .remove(HeaderName::from_static("x-blok-studio-key"));
    *inner.headers_mut() = parts.headers;
    // Fresh extensions: only here is a caller given.
    if let Some(lines) = lines {
        inner.extensions_mut().insert(lines);
    }
    if let Some(peer) = peer {
        inner.extensions_mut().insert(peer);
    }
    if let Some(checks) = checks {
        inner.extensions_mut().insert(checks);
    }
    inner.extensions_mut().insert(kept);
    inner.extensions_mut().insert(session.caller.clone());
    let router = session.project.router.clone();
    let answer = match router.oneshot(inner).await {
        Ok(answer) => answer,
        Err(never) => match never {},
    };
    until_it_ends(without_the_store(answer).await, session, now_ms)
}

/// The answer, unless the project's database failed: what a driver says of that may name the
/// database and its user, which are not of whoever looks.
async fn without_the_store(answer: Response) -> Response {
    if answer.status() != StatusCode::INTERNAL_SERVER_ERROR {
        return answer;
    }
    let (parts, body) = answer.into_parts();
    let body = axum::body::to_bytes(body, ERROR_MAX).await;
    let body = body.unwrap_or_default();
    let said: Value = serde_json::from_slice(&body).unwrap_or_default();
    let code = said["errorType"]
        .as_str()
        .or_else(|| said["error"].as_str());
    match code {
        Some("store_sql_error") => database_unavailable(),
        Some(TOO_MUCH) => {
            let message = "This is too large for Studio to show.";
            refuse(StatusCode::UNPROCESSABLE_ENTITY, TOO_MUCH, message)
        }
        _ => Response::from_parts(parts, Body::from(body)),
    }
}

fn database_unavailable() -> Response {
    let message = "The project's database did not answer. Try again in a moment.";
    refuse(StatusCode::BAD_GATEWAY, "database_unavailable", message)
}

fn is_live(answer: &Response) -> bool {
    let kind = answer.headers().get(header::CONTENT_TYPE);
    kind.is_some_and(|kind| kind.as_bytes().starts_with(b"text/event-stream"))
}

/// The answer, holding the person's `slot` until the browser has it all.
fn until_it_is_sent(answer: Response, slot: OwnedSemaphorePermit) -> Response {
    let (parts, body) = answer.into_parts();
    let body = body.into_data_stream().inspect(move |_| {
        let _ = &slot;
    });
    Response::from_parts(parts, Body::from_stream(body))
}

/// A live view ends with its session, and holds the project's connections until then.
fn until_it_ends(answer: Response, session: &Arc<Session>, now_ms: u64) -> Response {
    if !is_live(&answer) {
        return answer;
    }
    let left = Duration::from_millis(session.ends_at_ms.saturating_sub(now_ms));
    let project = Arc::clone(&session.project);
    let mut alive = session.alive.subscribe();
    let (parts, body) = answer.into_parts();
    let ends = Box::pin(async move {
        // Nothing is ever sent: it changes when no session holds the other half.
        let _ = tokio::time::timeout(left, alive.changed()).await;
        drop(project);
    });
    let body = body.into_data_stream().take_until(ends);
    Response::from_parts(parts, Body::from_stream(body))
}

/// An answer that takes minutes ends when nobody has the session any more, or whoever was taken out of
/// the project would still get it. One of the same person that takes its place goes on with it.
fn while_somebody_is_in(answer: Response, session: &Arc<Session>) -> Response {
    let project = Arc::clone(&session.project);
    let mut alive = session.alive.subscribe();
    let (parts, body) = answer.into_parts();
    let ends = Box::pin(async move {
        let _ = alive.changed().await;
        drop(project);
    });
    let body = body.into_data_stream().take_until(ends);
    Response::from_parts(parts, Body::from_stream(body))
}

/// The cookie of a project's session. `__Host-`: no app under the same domain can set one, so nobody
/// is put in a session of somebody else's; plain HTTP on this machine cannot have it.
fn cookie_name(project: &str, plain: bool) -> String {
    let host = if plain { "" } else { "__Host-" };
    format!("{host}blok_studio_{project}")
}

/// What the session of `headers` is kept as: with its project, so one project's cookie under the
/// name of another opens nothing.
fn kept_as(project: &str, headers: &HeaderMap) -> Option<String> {
    let name = cookie_name(project, is_this_machine(headers));
    let lines = headers.get_all(header::COOKIE).iter();
    let mut lines = lines.filter_map(|line| line.to_str().ok());
    let id = lines.find_map(|line| blok_http::parse_cookie_header(line).remove(&name))?;
    Some(hash_of([project, id.as_str()]))
}

fn with_cookie(project: &str, id: &str, seconds: u64, plain: bool) -> Response {
    let (name, secure) = (
        cookie_name(project, plain),
        if plain { "" } else { "; Secure" },
    );
    let cookie =
        format!("{name}={id}; Path=/; Max-Age={seconds}; HttpOnly; SameSite=Strict{secure}");
    (StatusCode::NO_CONTENT, [(header::SET_COOKIE, cookie)]).into_response()
}

fn not_opened(why: NotOpened, project: &str) -> Response {
    match why {
        NotOpened::Revoked => no_grant(NoGrant::Ticket, project),
        NotOpened::Full => {
            let message = "Too many people have the Studio open. Try again in a few minutes.";
            refuse(StatusCode::SERVICE_UNAVAILABLE, "studio_full", message)
        }
    }
}

fn no_grant(why: NoGrant, project: &str) -> Response {
    let (status, code, message) = match why {
        NoGrant::Ticket => (
            StatusCode::UNAUTHORIZED,
            "invalid_ticket",
            "This ticket opens nothing: it was used, it expired, or it is of another project.",
        ),
        NoGrant::NoDatabase => (
            StatusCode::CONFLICT,
            "no_database",
            "This project has no database yet. Publish it first.",
        ),
        NoGrant::OwnDatabase => (
            StatusCode::CONFLICT,
            "own_database",
            "The Studio does not open here for a project whose database is outside BLOK Cloud.",
        ),
        NoGrant::Service | NoGrant::Panel => {
            let said = if why == NoGrant::Service {
                "it does not take this Studio's secret"
            } else {
                "it did not answer as expected"
            };
            eprintln!("[blok-studio] the panel traded no ticket of {project}: {said}");
            (
                StatusCode::BAD_GATEWAY,
                "panel_unavailable",
                "The panel did not answer. Try again in a moment.",
            )
        }
    };
    refuse(status, code, message)
}

/// The code alone goes to the log: a driver's message may name the database.
fn did_not_open(project: &str, err: &BlokError) -> Response {
    eprintln!("[blok-studio] {project} did not open: {}", err.code);
    if ["studio_app_too_old", NOT_PUBLISHED].contains(&err.code.as_str()) {
        return refuse(StatusCode::CONFLICT, &err.code, &err.message);
    }
    if [TOO_LARGE, TOO_MUCH].contains(&err.code.as_str()) {
        let message = "The last release of this project is too large for Studio to show.";
        return refuse(StatusCode::CONFLICT, TOO_LARGE, message);
    }
    database_unavailable()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn a_project_is_the_first_part_of_an_address() {
        assert_eq!(project_of("/p_1/__blok/x"), Some(("p_1", "/__blok/x")));
        assert_eq!(project_of("/p-1"), Some(("p-1", "")));
        let long = format!("/{}/", "a".repeat(65));
        for path in [
            "/",
            "//evil.example",
            "/__blok/studio/",
            "/a%2fb/",
            "/a.b/",
            "/a;b/",
            &long,
        ] {
            assert_eq!(project_of(path), None, "{path}");
        }
    }

    #[tokio::test]
    async fn a_closed_request_keeps_its_place_while_its_work_goes_on() {
        let place = Arc::new(tokio::sync::Semaphore::new(1));
        let room = Room::new(None);
        let turn = room.turn("ana", Some(&place), 0).await.unwrap();
        let (finish, finished) = tokio::sync::oneshot::channel::<()>();
        let work = async move {
            let _ = finished.await;
            StatusCode::OK.into_response()
        };
        // The browser goes away with the work half done.
        let soon = Duration::from_millis(20);
        let left = tokio::time::timeout(soon, to_its_end(work, turn, A_LOOK_ENDS)).await;
        assert!(left.is_err());
        assert_eq!(place.available_permits(), 0);
        finish.send(()).unwrap();
        let free = tokio::time::timeout(Duration::from_secs(5), place.acquire()).await;
        assert!(free.is_ok());
        drop(free);
        // One that never ends is given up, and its place with it.
        let turn = room.turn("ana", Some(&place), 0).await.unwrap();
        let (answer, _slot) = to_its_end(std::future::pending(), turn, soon)
            .await
            .unwrap();
        assert_eq!(answer.status(), StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(place.available_permits(), 1);
    }
}
