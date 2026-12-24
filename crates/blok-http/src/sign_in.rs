//! What happens when a page route turns a visitor away (BLOK-249): the trip to blok.json
//! `inertia.login`, why the session they sent was refused, and the stop of a page and a sign-in
//! page that keep sending the browser to each other.
//!
//! A sign-in page that renews the session by itself and goes back is a loop whenever the host
//! refuses the new session too (two signing keys, a cookie the browser drops, a clock far off).
//! Every answer in it is a 200 or a 302, so nothing fails and no log says a word. The host counts
//! the trips in a cookie that lives [`WINDOW_SECS`], renewed by each trip: after [`MAX_TRIPS`] in a
//! row the visitor gets an error page with a link to the sign-in page, and the log says why.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::{LazyLock, Mutex, PoisonError};

use blok_domain::response::is_local_path;
use blok_engine::Logger;
use serde_json::{Value, json};

use crate::handler::{HttpAnswer, HttpRequest, request_cookies};
use crate::inertia::{Inertia, redirect};

/// The error a stopped loop answers, with status 401.
pub const CODE_SIGN_IN_LOOP: &str = "sign_in_loop";
/// Why [`crate::Authenticator::refusal`] refuses a session that is only over: the one reason
/// that is no sign of a fault.
pub const REFUSED_EXPIRED: &str = "expired";

/// The query parameter that tells the sign-in page which page was asked for.
const RETURN_TO: &str = "returnTo";

const TRIPS_COOKIE: &str = "blok_sign_in_trips";
const TRIPS_ATTRS: &str = "Path=/; HttpOnly; Secure; SameSite=Lax";
/// Trips to the sign-in page in a row before the host stops sending the browser there.
const MAX_TRIPS: u32 = 5;
/// Trips further apart than this are a person's, not a loop's.
const WINDOW_SECS: u32 = 10;
/// A refused session is logged at most this often per reason: a token is anyone's to send.
const LOG_EVERY_MS: u64 = 60_000;

/// A page refused with 401, on an app with a sign-in page at `login`: the redirect there, or
/// `Err` with the 401 to render once the browser has made the trip [`MAX_TRIPS`] times in a row.
/// `refusal` is why the session the request carried was refused; the sign-in page reads it as
/// `flash.session` (`expired` or `refused`).
pub(crate) fn to_login(
    request: &HttpRequest,
    (setup, login, url): (&Inertia, &str, &str),
    refusal: Option<&str>,
    log: &dyn Logger,
) -> Result<HttpAnswer, HttpAnswer> {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let trips = trips(request);
    if trips >= MAX_TRIPS {
        let why = refusal.unwrap_or("the request carried no session");
        log.error(&format!(
            "sign-in loop stopped: {path} and {login} sent one browser to each other {trips} times within seconds ({why})"
        ));
        return Err(stopped(login));
    }
    let mut headers = vec![(
        "Set-Cookie".to_owned(),
        format!(
            "{TRIPS_COOKIE}={}; Max-Age={WINDOW_SECS}; {TRIPS_ATTRS}",
            trips + 1
        ),
    )];
    if let Some(why) = refusal {
        let session = if why == REFUSED_EXPIRED {
            REFUSED_EXPIRED
        } else {
            "refused"
        };
        let saved = json!({ "flash": { "session": session } });
        headers.extend(
            setup
                .flash_cookie(&saved)
                .map(|line| ("Set-Cookie".to_owned(), line)),
        );
    }
    Ok(redirect(
        headers,
        &with_return(login, url, request),
        request,
    ))
}

/// `login` with the page the visitor asked for as `returnTo`, for the sign-in form to send them
/// back to (BLOK-282). Only a page opened with a GET, on this site: a path like `//host` would
/// read as another site in the redirect that follows.
fn with_return(login: &str, url: &str, request: &HttpRequest) -> String {
    if !request.method.eq_ignore_ascii_case("GET") || url == "/" || !is_local_path(url) {
        return login.to_owned();
    }
    let mut to = login.to_owned();
    to.push(if login.contains('?') { '&' } else { '?' });
    to.push_str(RETURN_TO);
    to.push('=');
    for byte in url.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/".contains(&byte) {
            to.push(char::from(byte));
        } else {
            let _ = write!(to, "%{byte:02X}");
        }
    }
    to
}

/// The 401 that ends a loop. Its count is cleared, so signing in again starts from zero.
fn stopped(login: &str) -> HttpAnswer {
    let mut ans = HttpAnswer::json(
        401,
        json!({
            "error": CODE_SIGN_IN_LOOP,
            "message": "Signing in did not work: the server refused the session several times in a row, so it stopped trying. Sign in again; if this page comes back, the server's log says why.",
            "login": login,
        }),
    );
    ans.headers.push((
        "Set-Cookie".to_owned(),
        format!("{TRIPS_COOKIE}=; Max-Age=0; {TRIPS_ATTRS}"),
    ));
    ans
}

fn trips(request: &HttpRequest) -> u32 {
    request_cookies(request)
        .get(TRIPS_COOKIE)
        .and_then(Value::as_str)
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

/// Logs why a session was refused, unless it only expired: without this line a server that signs
/// with one key and checks with another looks healthy.
pub(crate) fn log_refusal(why: &'static str, now_ms: u64, log: &dyn Logger) {
    static LOGGED: LazyLock<Mutex<BTreeMap<&'static str, u64>>> = LazyLock::new(Mutex::default);
    if why == REFUSED_EXPIRED {
        return;
    }
    let mut logged = LOGGED.lock().unwrap_or_else(PoisonError::into_inner);
    if logged
        .get(why)
        .is_some_and(|at| now_ms < at.saturating_add(LOG_EVERY_MS))
    {
        return;
    }
    logged.insert(why, now_ms);
    drop(logged);
    log.info(&format!(
        "session refused: {why} (said at most once a minute)"
    ));
}
