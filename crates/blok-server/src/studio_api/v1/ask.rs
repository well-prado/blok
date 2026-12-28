//! `POST /__blok/api/v1/ask`: a workflow asked for in words, with the person's own AI model
//! (BLOK-451), and `/ai/key`, the account it is asked with. Under `blokctl dev` that account is in
//! a file of the person's; the Studio of a published app keeps none, and gives it sealed to the
//! browser (BLOK-697).

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use blok_domain::{BlokError, ErrorCategory};
use futures::future::BoxFuture;
use serde_json::{Value, json};

use super::check;
use super::files::{Headers, Refused, may_act};
use crate::studio_api::StudioState;
use crate::studio_api::access::sign_in::is_this_machine;
use crate::studio_api::access::{Caller, recorded_as};
use crate::studio_api::ask::{Account, Ask, Assistant, Browser, Callable, Known, Person};
use crate::studio_api::gate::Room;

const ASK: &str = "/__blok/api/v1/ask";
/// A model thinks for minutes, and what is in front of a server ends a request that says nothing
/// for one or two.
const SAYS_SOMETHING: Duration = Duration::from_secs(15);
/// The longest answer: a workflow and its problems.
const ANSWER_MOST: usize = 16 << 20;

/// Of the file's path, in the record.
const FILE_SHOWN: usize = 300;

pub(super) fn router() -> Router<StudioState> {
    Router::new()
        .route(
            "/__blok/api/v1/ai/key",
            get(account).put(keep).delete(forget),
        )
        .route("/__blok/api/v1/ask", post(write))
}

/// What the browser keeps of a person's account, taken from its cookies by the gate, which knows
/// who they are to the panel.
#[derive(Clone)]
pub(in crate::studio_api) struct KeptByBrowser(Person);

impl KeptByBrowser {
    pub(in crate::studio_api) fn of(person: &str, headers: &HeaderMap) -> Self {
        Self(Person {
            id: Some(format!("panel:{person}")),
            kept: sealed_in(headers),
        })
    }
}

/// The memory a check takes in a Studio of many projects.
#[derive(Clone)]
pub(in crate::studio_api) struct CheckRoom {
    pub room: Arc<Room>,
    pub person: String,
    pub bytes: u64,
}

/// Who asks of the model.
pub(super) struct Asker(pub Person);

#[axum::async_trait]
impl<S: Send + Sync> FromRequestParts<S> for Asker {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        if let Some(KeptByBrowser(person)) = parts.extensions.get() {
            return Ok(Self(person.clone()));
        }
        let caller = parts.extensions.get::<Caller>();
        let id = caller.map(|caller| match &caller.key {
            Some(key) => format!("key:{}", key.id),
            None => format!("token:{}", caller.who),
        });
        let kept = id.as_ref().and_then(|_| sealed_in(&parts.headers));
        Ok(Self(Person { id, kept }))
    }
}

/// `__Host-`: no other app under the same domain can set one, and so have a person ask with an
/// account that is not theirs; plain HTTP on this machine cannot have it.
const fn cookie_name(plain: bool) -> &'static str {
    if plain {
        "blok_studio_ai"
    } else {
        "__Host-blok_studio_ai"
    }
}

fn sealed_in(headers: &HeaderMap) -> Option<String> {
    let name = cookie_name(is_this_machine(headers));
    let lines = headers.get_all(header::COOKIE).iter();
    let mut lines = lines.filter_map(|line| line.to_str().ok());
    lines.find_map(|line| blok_http::parse_cookie_header(line).remove(name))
}

fn set_cookie(browser: &Browser, plain: bool) -> Option<HeaderValue> {
    let (sealed, seconds) = match browser {
        Browser::Same => return None,
        Browser::Keep { sealed, seconds } => (sealed.as_str(), *seconds),
        Browser::Forget => ("", 0),
    };
    let secure = if plain { "" } else { "; Secure" };
    let name = cookie_name(plain);
    let cookie =
        format!("{name}={sealed}; Path=/; Max-Age={seconds}; HttpOnly; SameSite=Strict{secure}");
    HeaderValue::from_str(&cookie).ok()
}

fn assistant(state: &StudioState) -> Result<Arc<dyn Assistant>, Refused> {
    state.assistant.clone().ok_or_else(|| {
        let why = "This app runs what was deployed. Ask where the project is, with blokctl dev, or give this Studio the project's repository: blok.json \"studio\": { \"git\" }.";
        let category = ErrorCategory::Configuration;
        Refused(BlokError::new("read_only", why, "studio.ask", category))
    })
}

fn told((account, browser): (Value, Browser), headers: &HeaderMap) -> Response {
    let mut answer = Json(account).into_response();
    if let Some(cookie) = set_cookie(&browser, is_this_machine(headers)) {
        answer.headers_mut().insert(header::SET_COOKIE, cookie);
    }
    answer
}

async fn account(
    State(state): State<StudioState>,
    Asker(person): Asker,
) -> Result<Json<Value>, Refused> {
    Ok(Json(assistant(&state)?.account(&person)))
}

async fn keep(
    State(state): State<StudioState>,
    headers: Headers,
    Asker(person): Asker,
    Json(account): Json<Account>,
) -> Result<Response, Refused> {
    may_act(&state, &headers)?;
    let kept = assistant(&state)?.keep(&person, &account);
    Ok(told(kept.map_err(Refused)?, &headers))
}

async fn forget(State(state): State<StudioState>, headers: Headers) -> Result<Response, Refused> {
    may_act(&state, &headers)?;
    Ok(told(
        assistant(&state)?.forget().map_err(Refused)?,
        &headers,
    ))
}

async fn write(
    State(state): State<StudioState>,
    headers: Headers,
    caller: Option<Extension<Caller>>,
    room: Option<Extension<CheckRoom>>,
    Asker(person): Asker,
    Json(ask): Json<Ask>,
) -> Result<Response, Refused> {
    may_act(&state, &headers)?;
    let assistant = assistant(&state)?;
    let known = known(&state, &ask.file, room.map(|Extension(room)| room));
    // It is recorded here and not by the guard, which would write down how it began and not how
    // it ended.
    let work = async move {
        let caller = caller.map(|Extension(caller)| caller);
        let file: String = ask.file.chars().take(FILE_SHOWN).collect();
        let target = format!("{ASK}/{file}");
        let work = async {
            let made = assistant.write(person, ask, known).await;
            made.map(Json).map_err(Refused).into_response()
        };
        recorded_as(&state, caller.as_ref(), ("POST", ASK), target, work).await
    };
    Ok(patient(Box::pin(work), SAYS_SOMETHING).await)
}

/// The answer of `work`. When it takes long, spaces go first, which JSON ignores, and the status is
/// 200 whatever comes: the page looks for an `error` in the body. Whoever closes the request stops
/// the work.
async fn patient(mut work: BoxFuture<'static, Response>, every: Duration) -> Response {
    if let Ok(answer) = tokio::time::timeout(every, &mut work).await {
        return answer;
    }
    let pieces = futures::stream::unfold(Some(work), move |work| async move {
        let mut work = work?;
        match tokio::time::timeout(every, &mut work).await {
            Ok(answer) => {
                let body = axum::body::to_bytes(answer.into_body(), ANSWER_MOST).await;
                let too_large = |_| {
                    let why = "The model's answer is too long.";
                    json!({ "error": "ai_too_long", "message": why })
                        .to_string()
                        .into()
                };
                Some((body.unwrap_or_else(too_large), None))
            }
            Err(_) => Some((Bytes::from_static(b" "), Some(work))),
        }
    });
    let pieces = futures::StreamExt::map(pieces, Ok::<_, Infallible>);
    let headers = [
        (header::CONTENT_TYPE, "application/json"),
        // A proxy that compressed it would hold the spaces back.
        (header::CACHE_CONTROL, "no-store, no-transform"),
    ];
    (headers, Body::from_stream(pieces)).into_response()
}

fn known(state: &StudioState, file: &str, room: Option<CheckRoom>) -> Known {
    let of_file = |id: &String| {
        let source = state.workflow_sources.get(id);
        source.is_some_and(|source| source.file == file)
    };
    let others = state.workflows.iter().filter(|(id, _)| !of_file(id));
    let workflows = others.map(|(id, workflow)| Callable {
        id: id.clone(),
        description: workflow.description.clone(),
        input: workflow.input.as_ref().map(|input| json!(input)),
    });
    let connections = state.shelf.as_ref().and_then(|shelf| shelf.connected());
    let (of, file) = (state.clone(), file.to_owned());
    Known {
        nodes: Arc::clone(&state.contracts),
        workflows: workflows.collect(),
        connections: connections.unwrap_or_default().into_iter().collect(),
        check: Arc::new(move |text| {
            Box::pin(checked(of.clone(), file.clone(), text, room.clone()))
        }),
    }
}

/// Away from the requests: it reads the project's files.
async fn checked(
    state: StudioState,
    file: String,
    text: String,
    room: Option<CheckRoom>,
) -> Option<Value> {
    let work = match &room {
        Some(of) => of.room.work(&of.person, of.bytes).await,
        None => None,
    };
    // It goes on when nobody waits for it any more, and so does its memory.
    let check = move || {
        let checked = check::text(&state, &file, &text);
        drop(work);
        checked
    };
    tokio::task::spawn_blocking(check).await.ok()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const SOON: Duration = Duration::from_millis(20);

    async fn text(answer: Response) -> String {
        let body = axum::body::to_bytes(answer.into_body(), 1_000).await;
        String::from_utf8(body.unwrap().to_vec()).unwrap()
    }

    fn refused() -> Response {
        let why = "It said no.";
        let err = BlokError::new("ai_declined", why, "x", ErrorCategory::Validation);
        Refused(err).into_response()
    }

    #[tokio::test]
    async fn a_long_answer_says_something_until_it_comes() {
        let quick = patient(Box::pin(async { refused() }), SOON).await;
        assert_eq!(quick.status(), 422);
        let slow = async {
            tokio::time::sleep(SOON * 5).await;
            refused()
        };
        let slow = patient(Box::pin(slow), SOON).await;
        assert_eq!(slow.status(), 200);
        let said = text(slow).await;
        assert!(said.starts_with("  "), "{said}");
        let said: Value = serde_json::from_str(&said).unwrap();
        assert_eq!(said["error"], "ai_declined");
    }

    #[tokio::test]
    async fn who_closes_the_request_stops_the_work() {
        let held = Arc::new(());
        let holds = Arc::clone(&held);
        let never = async move {
            let answer = std::future::pending::<Response>().await;
            drop(holds);
            answer
        };
        let answer = patient(Box::pin(never), SOON).await;
        assert_eq!(Arc::strong_count(&held), 2);
        drop(answer);
        assert_eq!(Arc::strong_count(&held), 1);
    }

    #[test]
    fn the_browser_gives_the_account_to_this_studio_alone() {
        let keep = Browser::Keep {
            sealed: "abc".to_owned(),
            seconds: 9,
        };
        let line = |browser, plain| {
            let cookie = set_cookie(browser, plain);
            cookie.map(|cookie| cookie.to_str().unwrap().to_owned())
        };
        assert_eq!(
            line(&keep, false).unwrap(),
            "__Host-blok_studio_ai=abc; Path=/; Max-Age=9; HttpOnly; SameSite=Strict; Secure"
        );
        assert!(line(&Browser::Forget, true).unwrap().contains("Max-Age=0"));
        assert_eq!(line(&Browser::Same, true), None);
    }
}
