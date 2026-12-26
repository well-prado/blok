//! Who was refused by the origin lock (BLOK-399): a caller that goes around the edge wakes a sleeping
//! app like any other, and neither the edge nor the platform sees it, so the app is the one to say so.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use axum::extract::{ConnectInfo, Request};
use axum::http::header;
use serde_json::{Value, json};

/// Lines written each minute; a flood is counted, not logged.
const PER_MINUTE: u32 = 10;
const MINUTE: Duration = Duration::from_secs(60);
/// The longest text of the caller's that a line keeps.
const MAX_CHARS: usize = 200;

#[derive(Debug, Default)]
struct Window {
    since: Option<Instant>,
    written: u32,
    skipped: u64,
}

/// Writes a line for each refusal, up to [`PER_MINUTE`].
#[derive(Debug, Default)]
pub(crate) struct Refusals(Mutex<Window>);

impl Refusals {
    pub(crate) fn note(&self, req: &Request) {
        if let Some(skipped) = self.admit(Instant::now()) {
            eprintln!("{}", line(req, skipped));
        }
    }

    /// Whether this refusal is written, and how many were not since the last one that was.
    fn admit(&self, now: Instant) -> Option<u64> {
        let mut w = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if w.since.is_none_or(|t| now.duration_since(t) >= MINUTE) {
            w.since = Some(now);
            w.written = 0;
        }
        if w.written >= PER_MINUTE {
            w.skipped += 1;
            return None;
        }
        w.written += 1;
        Some(std::mem::take(&mut w.skipped))
    }
}

/// The path goes without its query, which may hold a secret. The address is the last one of
/// `X-Forwarded-For`, which the proxy next to the app wrote; the ones before it are the caller's word.
fn line(req: &Request, skipped: u64) -> Value {
    let text = |name: header::HeaderName| {
        let value = req.headers().get(name)?;
        Some(cut(&String::from_utf8_lossy(value.as_bytes())))
    };
    let forwarded = req
        .headers()
        .get_all("x-forwarded-for")
        .iter()
        .next_back()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.rsplit(',').next())
        .map(|v| cut(v.trim()));
    let peer = req
        .extensions()
        .get::<ConnectInfo<std::net::SocketAddr>>()
        .map(|ConnectInfo(addr)| addr.ip().to_string());
    let mut line = json!({
        "tsMs": crate::telemetry::now_unix_ms(),
        "level": "warn",
        "msg": "request refused: it did not come through the edge",
        "error": "forbidden_origin",
        "method": req.method().as_str(),
        "path": cut(req.uri().path()),
        "userAgent": text(header::USER_AGENT),
        "ip": forwarded.or(peer),
    });
    if skipped > 0 {
        line["skipped"] = json!(skipped);
    }
    line
}

fn cut(text: &str) -> String {
    text.chars().take(MAX_CHARS).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_says_who_asked_for_what_without_the_query() {
        let req = Request::builder()
            .method("POST")
            .uri("/hook/x?token=hush")
            .header("user-agent", "Robot/1")
            .header("x-forwarded-for", "10.9.9.9, 203.0.113.9")
            .body(axum::body::Body::empty())
            .unwrap();
        let line = line(&req, 3);
        assert_eq!(line["method"], "POST");
        assert_eq!(line["path"], "/hook/x");
        assert_eq!(line["userAgent"], "Robot/1");
        assert_eq!(line["ip"], "203.0.113.9");
        assert_eq!(line["skipped"], 3);
        assert!(!line.to_string().contains("hush"));
    }

    #[test]
    fn a_flood_writes_ten_lines_a_minute_and_counts_the_rest() {
        let log = Refusals::default();
        let start = Instant::now();
        let written = (0..25).filter(|_| log.admit(start).is_some()).count();
        assert_eq!(written, 10);
        assert_eq!(log.admit(start + MINUTE), Some(15));
        assert_eq!(log.admit(start + MINUTE), Some(0));
    }
}
