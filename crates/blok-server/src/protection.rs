//! Deployment protection (BLOK Cloud CLOUD-140, like Vercel's): an app's non-production hosts,
//! such as one deploy's own URL, answer only a caller that proves access. Production stays public.
//!
//! `BLOK_PROTECTED_HOSTS` lists the protected host patterns (comma separated, `*` matches any
//! run of characters, so `ca-shop---*` covers every deploy label of the app `ca-shop`).
//! `BLOK_PROTECTION_SECRET` is the project's bypass secret. A request to a protected host passes
//! when one of these holds:
//!
//! - its `x-blok-protection-bypass` header is the secret or a valid signed token (CI, agents);
//! - its query carries `x-blok-protection-bypass=<signed token>` (a link from the panel): the
//!   answer is a redirect to the same URL without it, setting a cookie that lasts as long as the
//!   token, at most 12 hours;
//! - it carries that cookie, still valid.
//!
//! A signed token is `v1.<expiry, unix seconds>.<HMAC-SHA256 hex of "v1.<expiry>" by the secret>`.
//! `/health` and `/ready` stay open for the platform's probes. Every answer from a protected host
//! carries `X-Robots-Tag: noindex`.

use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::json;
use subtle::ConstantTimeEq;

use crate::operator::Secret;

/// The header (and query parameter) that carries the bypass.
pub const BYPASS: &str = "x-blok-protection-bypass";
/// The cookie a signed link leaves.
pub const COOKIE: &str = "__blok_protection";
/// A cookie lasts at most this long, whatever the link's expiry.
const COOKIE_MAX_SECS: u64 = 12 * 3600;

/// The protected hosts and the project's bypass secret.
#[derive(Clone, Debug)]
pub struct Protection {
    pub hosts: Vec<String>,
    pub secret: Secret,
}

impl Protection {
    /// From `BLOK_PROTECTED_HOSTS` and `BLOK_PROTECTION_SECRET`; none unless both are set.
    pub fn from_values(hosts: Option<String>, secret: Option<String>) -> Option<Self> {
        let secret = secret.filter(|s| s.len() >= 16)?;
        let hosts: Vec<String> = hosts?
            .split(',')
            .map(|h| h.trim().to_ascii_lowercase())
            .filter(|h| !h.is_empty())
            .collect();
        (!hosts.is_empty()).then_some(Self {
            hosts,
            secret: Secret(secret),
        })
    }

    fn covers(&self, host: &str) -> bool {
        self.hosts.iter().any(|p| glob(p, host))
    }
}

/// `*` matches any run of characters (none included); everything else matches itself.
pub fn glob(pattern: &str, text: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let (Some(first), Some(last)) = (parts.first(), parts.last()) else {
        return false;
    };
    if parts.len() == 1 {
        return pattern == text;
    }
    if !text.starts_with(first) || text.len() < first.len() + last.len() || !text.ends_with(last) {
        return false;
    }
    let mut rest = &text[first.len()..text.len() - last.len()];
    for part in &parts[1..parts.len() - 1] {
        match rest.find(part) {
            Some(at) => rest = &rest[at + part.len()..],
            None => return false,
        }
    }
    true
}

/// A signed token for `expires` (unix seconds).
pub fn sign(secret: &str, expires: u64) -> String {
    let payload = format!("v1.{expires}");
    let mac = blok_http::sign_hmac_hex(secret.as_bytes(), payload.as_bytes());
    format!("{payload}.{mac}")
}

/// The expiry of a valid signed token, or `None`.
pub fn verify(secret: &str, token: &str, now: u64) -> Option<u64> {
    let mut parts = token.splitn(3, '.');
    let (Some("v1"), Some(exp), Some(mac)) = (parts.next(), parts.next(), parts.next()) else {
        return None;
    };
    let expires: u64 = exp.parse().ok()?;
    let want = sign(secret, expires);
    let ok = bool::from(want.as_bytes().ct_eq(format!("v1.{exp}.{mac}").as_bytes()));
    (ok && expires > now).then_some(expires)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn host_of(headers: &HeaderMap) -> String {
    let raw = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    raw.rsplit_once(':')
        .filter(|(_, port)| port.chars().all(|c| c.is_ascii_digit()))
        .map_or(raw, |(h, _)| h)
        .to_ascii_lowercase()
}

fn cookie_value(headers: &HeaderMap) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == COOKIE)
        .map(|(_, v)| v.to_owned())
}

/// The query's bypass token, and the URL without it.
fn query_token(uri: &Uri) -> Option<(String, String)> {
    let query = uri.query()?;
    let mut token = None;
    let kept: Vec<&str> = query
        .split('&')
        .filter(|kv| match kv.split_once('=') {
            Some((k, v)) if k == BYPASS => {
                token = Some(v.to_owned());
                false
            }
            _ => true,
        })
        .collect();
    let path = uri.path();
    let rest = if kept.is_empty() {
        path.to_owned()
    } else {
        format!("{path}?{}", kept.join("&"))
    };
    token.map(|t| (t, rest))
}

/// What one request to a protected host gets.
enum Verdict {
    Pass,
    SetCookie { location: String, cookie: String },
    Refuse,
}

fn judge(p: &Protection, req: &Request, now: u64) -> Verdict {
    let secret = p.secret.0.as_str();
    if matches!(req.uri().path(), "/health" | "/ready") {
        return Verdict::Pass;
    }
    if let Some(v) = req.headers().get(BYPASS).and_then(|v| v.to_str().ok()) {
        let plain = bool::from(v.as_bytes().ct_eq(secret.as_bytes()));
        if plain || verify(secret, v, now).is_some() {
            return Verdict::Pass;
        }
    }
    if let Some((token, location)) = query_token(req.uri())
        && let Some(expires) = verify(secret, &token, now)
    {
        let until = expires.min(now + COOKIE_MAX_SECS);
        let max_age = until.saturating_sub(now);
        let value = sign(secret, until);
        let cookie =
            format!("{COOKIE}={value}; Path=/; Max-Age={max_age}; HttpOnly; Secure; SameSite=Lax");
        return Verdict::SetCookie { location, cookie };
    }
    if cookie_value(req.headers()).is_some_and(|c| verify(secret, &c, now).is_some()) {
        return Verdict::Pass;
    }
    Verdict::Refuse
}

/// Middleware: guards the protected hosts (see the module docs); other hosts pass untouched.
pub async fn protect(State(p): State<Arc<Protection>>, mut req: Request, next: Next) -> Response {
    if !p.covers(&host_of(req.headers())) {
        return next.run(req).await;
    }
    let mut res = match judge(&p, &req, now_secs()) {
        Verdict::Pass => {
            req.headers_mut().remove(BYPASS);
            next.run(req).await
        }
        Verdict::SetCookie { location, cookie } => set_cookie(&location, &cookie),
        Verdict::Refuse => refused(),
    };
    res.headers_mut()
        .insert("x-robots-tag", HeaderValue::from_static("noindex"));
    res
}

fn set_cookie(location: &str, cookie: &str) -> Response {
    let mut res = StatusCode::TEMPORARY_REDIRECT.into_response();
    if let (Ok(loc), Ok(c)) = (
        HeaderValue::from_str(location),
        HeaderValue::from_str(cookie),
    ) {
        res.headers_mut().insert(header::LOCATION, loc);
        res.headers_mut().insert(header::SET_COOKIE, c);
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    res
}

fn refused() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        axum::Json(json!({
            "error": "deployment_protected",
            "message": "This deployment is protected: open it from the BLOK Cloud panel, or send the project's x-blok-protection-bypass header.",
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_match_deploy_labels_only() {
        assert!(glob(
            "ca-shop---*",
            "ca-shop---d12.blue.centralus.azurecontainerapps.io"
        ));
        assert!(!glob(
            "ca-shop---*",
            "ca-shop.blue.centralus.azurecontainerapps.io"
        ));
        assert!(glob("*.preview.example", "a.preview.example"));
        assert!(glob("a*b*c", "a-x-b-y-c"));
        assert!(!glob("a*b*c", "a-x-c"));
        assert!(glob("exact.example", "exact.example"));
    }

    #[test]
    fn tokens_expire_and_bind_to_the_secret() {
        let secret = "0123456789abcdef0123";
        let t = sign(secret, 2_000);
        assert_eq!(verify(secret, &t, 1_000), Some(2_000));
        assert_eq!(verify(secret, &t, 2_000), None);
        assert_eq!(verify("another-secret-0123456", &t, 1_000), None);
        assert_eq!(verify(secret, "v1.9999999999.00", 1_000), None);
        assert_eq!(verify(secret, "garbage", 1_000), None);
    }

    #[test]
    fn needs_both_values_and_a_long_secret() {
        assert!(Protection::from_values(Some("a*".into()), Some("short".into())).is_none());
        assert!(Protection::from_values(None, Some("0123456789abcdef".into())).is_none());
        let p = Protection::from_values(Some(" A* , ".into()), Some("0123456789abcdef".into()));
        assert_eq!(p.map(|p| p.hosts), Some(vec!["a*".to_owned()]));
    }

    #[test]
    fn the_link_parameter_leaves_the_url() {
        let uri: Uri = "/orders?x-blok-protection-bypass=v1.1.ab&page=2"
            .parse()
            .unwrap_or_default();
        assert_eq!(
            query_token(&uri),
            Some(("v1.1.ab".to_owned(), "/orders?page=2".to_owned()))
        );
    }
}
