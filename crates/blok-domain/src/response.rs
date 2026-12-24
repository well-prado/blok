//! A workflow's `response`: the headers and cookies an http route answers with besides its body
//! (`result`), rendered from the run like the body; the Inertia page the route renders, with the
//! `result` as its props; or where it sends the browser instead.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HttpResponse {
    /// Header name to a `${}` template; a value that renders to nothing sends no header.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub cookies: BTreeMap<String, Cookie>,
    /// The Inertia page component this route renders (`Orders/Show`); the `result` is its props.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page: Option<String>,
    /// How the page's props load and merge.
    #[serde(default, skip_serializing_if = "PageProps::is_empty")]
    pub props: PageProps,
    /// Props every page shares, `${}` templates (blok.json `inertia.share` fills them in); the
    /// page's own `result` wins over a shared prop of the same name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub share: BTreeMap<String, String>,
    /// One-shot messages for the next page the browser renders (`{ "success": "Saved." }`),
    /// `${}` templates, also inside an object or a list (the values a form was sent with); they
    /// ride a signed cookie into that page object's `flash`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub flash: BTreeMap<String, Value>,
    /// A path on this site to send the browser to instead (a `${}` template; one that renders to
    /// nothing redirects nowhere): 302, or 303 after PUT, PATCH or DELETE.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect: Option<String>,
    /// A URL to send the browser to with a full page load, on this site or off it (a payment
    /// page, an OAuth provider; a `${}` template): an Inertia visit gets 409 with
    /// `X-Inertia-Location`, which the client follows with `window.location`, anything else a
    /// 302 (303 after PUT, PATCH or DELETE). Never fill it from the request: that is an open
    /// redirect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Inertia's history encryption for this page, over blok.json `inertia.encryptHistory`.
    #[serde(
        default,
        rename = "encryptHistory",
        skip_serializing_if = "Option::is_none"
    )]
    pub encrypt_history: Option<bool>,
    /// The client drops its encrypted history (a logout): on this page, or with a `redirect` or
    /// `location`, on the next page.
    #[serde(
        default,
        rename = "clearHistory",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub clear_history: bool,
    /// A template of the answer's status, over the trigger's `status`; one that renders to nothing
    /// leaves the trigger's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// A key of the `result` that reads nothing is answered as null, not left out: for a client
    /// whose schema wants every key (BLOK-283).
    #[serde(
        default,
        rename = "absentAsNull",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub absent_as_null: bool,
    /// A condition of a live route with `as: "answer"`: true while there is nothing to answer yet
    /// (ADR 0064).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait: Option<String>,
}

/// How an Inertia page's props load, named as the protocol's page object names them. `deferred`
/// (group to props) and `optional` props skip the first visit: a deferred one loads with the
/// partial reload the client makes for its group, an optional one only when a reload asks for
/// it. A `once` prop ships until the client says it holds it. On a partial reload `merge` props
/// append to what the client has, `prepend` ones go first, `deepMerge` ones merge objects, and
/// `matchOn` (`feed.id`) merges list items by that key. A `scroll` prop is a page of an infinite
/// list: `{ data, previousPage, nextPage, currentPage, pageName? }`. A step reads
/// `${request.wants.<prop>}` to compute a deferred, optional or once prop only when it ships.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PageProps {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub deferred: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub optional: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub once: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub merge: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prepend: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deep_merge: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub match_on: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scroll: Vec<String>,
}

impl PageProps {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The props a step may leave out until the client asks for them.
    pub fn lazy(&self) -> impl Iterator<Item = &String> {
        self.deferred
            .values()
            .flatten()
            .chain(&self.optional)
            .chain(&self.once)
    }
}

/// An Inertia component name: segments of letters, digits, `_` and `-`, joined by `/`.
pub fn is_component(name: &str) -> bool {
    !name.is_empty()
        && name.split('/').all(|seg| {
            !seg.is_empty()
                && seg
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        })
}

/// A redirect stays on this site: a path from the root, never `//host` or `/\host`, which a
/// browser reads as another site. A tab is refused too: the URL parser drops it, so `/\t/host`
/// would reach the browser as `//host`.
pub fn is_local_path(url: &str) -> bool {
    url.starts_with('/')
        && !url.starts_with("//")
        && !url.starts_with("/\\")
        && !url.contains('\t')
        && header_value_ok(url)
}

/// A `location` a browser can load: an `https://` or `http://` URL with a host, or a path on
/// this site, with no control character.
pub fn is_location(url: &str) -> bool {
    let off_site = ["https://", "http://"]
        .iter()
        .find_map(|scheme| url.strip_prefix(scheme))
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with('/'));
    (off_site || is_local_path(url)) && header_value_ok(url)
}

/// One `Set-Cookie`, safe by default: `HttpOnly`, `Secure`, `SameSite=Lax`, `Path=/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Cookie {
    /// A `${}` template; a value that renders to nothing sends no cookie.
    pub value: String,
    /// Seconds; 0 deletes the cookie, none makes it last the browser session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_age: Option<MaxAge>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub domain: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub http_only: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secure: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub same_site: Option<SameSite>,
}

/// How long a cookie lasts, in seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum MaxAge {
    Seconds(i64),
    /// A `${}` template; one that renders to nothing sets no `Max-Age`.
    From(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SameSite {
    Strict,
    Lax,
    None,
}

impl Cookie {
    /// What is wrong with it before any run, if anything.
    pub fn problem(&self) -> Option<&'static str> {
        let attr_ok = |v: &Option<String>| {
            v.as_deref()
                .is_none_or(|v| !v.contains(';') && header_value_ok(v))
        };
        if !attr_ok(&self.path) || !attr_ok(&self.domain) {
            return Some("its path and domain cannot hold \";\" or control characters");
        }
        if matches!(&self.max_age, Some(MaxAge::From(t)) if !t.contains("${")) {
            return Some("its maxAge is text; give whole seconds, or a ${} template of them");
        }
        if self.same_site == Some(SameSite::None) && self.secure == Some(false) {
            return Some("sameSite \"None\" needs secure");
        }
        None
    }

    /// The `Set-Cookie` line for this cookie with its rendered value and `Max-Age`.
    pub fn line(&self, name: &str, value: &str, max_age: Option<i64>) -> Result<String, String> {
        if !value.bytes().all(cookie_octet) {
            return Err(format!(
                "Cookie \"{name}\" has a character a cookie value cannot carry (a space, quote, comma, semicolon, backslash or control character)."
            ));
        }
        let path = self.path.as_deref().unwrap_or("/");
        let mut parts = vec![format!("{name}={value}"), format!("Path={path}")];
        if let Some(domain) = &self.domain {
            parts.push(format!("Domain={domain}"));
        }
        if let Some(age) = max_age {
            parts.push(format!("Max-Age={age}"));
        }
        if self.http_only != Some(false) {
            parts.push("HttpOnly".to_owned());
        }
        if self.secure != Some(false) {
            parts.push("Secure".to_owned());
        }
        let same_site = match self.same_site.unwrap_or(SameSite::Lax) {
            SameSite::Strict => "Strict",
            SameSite::Lax => "Lax",
            SameSite::None => "None",
        };
        parts.push(format!("SameSite={same_site}"));
        Ok(parts.join("; "))
    }
}

/// A header or cookie name: an RFC 9110 token.
pub fn is_token(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

/// A header value without control characters (tab allowed), so it cannot start another header.
pub fn header_value_ok(value: &str) -> bool {
    !value.chars().any(|c| c.is_control() && c != '\t')
}

/// RFC 6265 `cookie-octet`.
fn cookie_octet(b: u8) -> bool {
    matches!(b, 0x21 | 0x23..=0x2B | 0x2D..=0x3A | 0x3C..=0x5B | 0x5D..=0x7E)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cookie(json: &str) -> Cookie {
        serde_json::from_str(json).unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn a_local_path_never_leaves_the_site() {
        assert!(is_local_path("/orders/1?x=a b"));
        for other in [
            "//evil.test",
            "/\\evil.test",
            "/\t/evil.test",
            "/\t\\evil.test",
            "https://evil.test",
            "/a\nb",
        ] {
            assert!(!is_local_path(other), "{other:?}");
        }
    }

    #[test]
    fn a_cookie_is_safe_by_default_and_refuses_what_could_split_it() {
        let plain = cookie(r#"{ "value": "x" }"#);
        assert_eq!(
            plain.line("sid", "a.b-c_d", None),
            Ok("sid=a.b-c_d; Path=/; HttpOnly; Secure; SameSite=Lax".to_owned())
        );
        let gone =
            cookie(r#"{ "value": "x", "maxAge": 0, "httpOnly": false, "sameSite": "Strict" }"#);
        assert_eq!(
            gone.line("sid", "", Some(0)),
            Ok("sid=; Path=/; Max-Age=0; Secure; SameSite=Strict".to_owned())
        );
        for bad in ["a b", "a;b", "a\r\nSet-Cookie: x=y", "a,b", "\"a\""] {
            assert!(plain.line("sid", bad, None).is_err(), "{bad:?}");
        }
        assert!(
            cookie(r#"{ "value": "x", "sameSite": "None", "secure": false }"#)
                .problem()
                .is_some()
        );
        assert!(
            cookie(r#"{ "value": "x", "path": "/; Domain=evil" }"#)
                .problem()
                .is_some()
        );
        assert!(
            cookie(r#"{ "value": "x", "maxAge": "3600" }"#)
                .problem()
                .is_some()
        );
        assert_eq!(
            cookie(r#"{ "value": "x", "maxAge": "${org.ttl}" }"#).problem(),
            None
        );
        assert!(serde_json::from_str::<Cookie>(r#"{ "value": "x", "maxage": 1 }"#).is_err());
        assert!(is_token("X-Request-Id") && !is_token("bad name") && !is_token(""));
        assert!(!header_value_ok("a\nb") && header_value_ok("a\tb"));
    }
}
