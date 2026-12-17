//! A workflow's `response`: the headers and cookies an http route answers with besides its body
//! (`result`), rendered from the run like the body; the Inertia page the route renders, with the
//! `result` as its props; or where it sends the browser instead.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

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
    /// A path on this site to send the browser to instead (a `${}` template; one that renders to
    /// nothing redirects nowhere): 302, or 303 after PUT, PATCH or DELETE.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect: Option<String>,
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
/// browser reads as another site.
pub fn is_local_path(url: &str) -> bool {
    url.starts_with('/')
        && !url.starts_with("//")
        && !url.starts_with("/\\")
        && header_value_ok(url)
}

/// One `Set-Cookie`, safe by default: `HttpOnly`, `Secure`, `SameSite=Lax`, `Path=/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Cookie {
    /// A `${}` template; a value that renders to nothing sends no cookie.
    pub value: String,
    /// Seconds; 0 deletes the cookie, none makes it last the browser session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_age: Option<i64>,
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
        if self.same_site == Some(SameSite::None) && self.secure == Some(false) {
            return Some("sameSite \"None\" needs secure");
        }
        None
    }

    /// The `Set-Cookie` line for this cookie with its rendered value.
    pub fn line(&self, name: &str, value: &str) -> Result<String, String> {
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
        if let Some(age) = self.max_age {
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
    fn a_cookie_is_safe_by_default_and_refuses_what_could_split_it() {
        let plain = cookie(r#"{ "value": "x" }"#);
        assert_eq!(
            plain.line("sid", "a.b-c_d"),
            Ok("sid=a.b-c_d; Path=/; HttpOnly; Secure; SameSite=Lax".to_owned())
        );
        let gone =
            cookie(r#"{ "value": "x", "maxAge": 0, "httpOnly": false, "sameSite": "Strict" }"#);
        assert_eq!(
            gone.line("sid", ""),
            Ok("sid=; Path=/; Max-Age=0; Secure; SameSite=Strict".to_owned())
        );
        for bad in ["a b", "a;b", "a\r\nSet-Cookie: x=y", "a,b", "\"a\""] {
            assert!(plain.line("sid", bad).is_err(), "{bad:?}");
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
        assert!(serde_json::from_str::<Cookie>(r#"{ "value": "x", "maxage": 1 }"#).is_err());
        assert!(is_token("X-Request-Id") && !is_token("bad name") && !is_token(""));
        assert!(!header_value_ok("a\nb") && header_value_ok("a\tb"));
    }
}
