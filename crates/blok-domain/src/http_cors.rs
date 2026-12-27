//! `cors`: which other sites' pages may call an http route from the browser (BLOK-297, ADR 0065).

use serde::{Deserialize, Serialize};

use crate::ir::{HttpMethod, HttpTrigger};

/// Any origin.
const ANY: &str = "*";
/// How long a browser remembers a preflight's answer when the route says nothing.
const MAX_AGE_SECS: u32 = 300;

/// `"cors": { "origins": ["*"], "expose": ["x-total"] }` on an http trigger.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct HttpCors {
    /// The sites whose pages may call (`https://app.example.com`), or `*` alone for any.
    pub origins: Vec<String>,
    /// Request headers a page may send; the ones it asks for when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<Vec<String>>,
    /// Answer headers a page may read besides the few every page reads; `*` for all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expose: Vec<String>,
    /// Seconds a browser remembers what the preflight answered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age: Option<u32>,
}

/// blok.json `defaults.cors`: `cors` of every route whose path starts with `prefix`; the longest
/// prefix wins, and a route's own `cors` wins over all.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CorsOfPrefix {
    pub prefix: String,
    pub origins: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headers: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expose: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_age: Option<u32>,
}

/// The `cors` a route at `path` gets from the project's defaults.
#[must_use]
pub fn cors_for(all: &[CorsOfPrefix], path: &str) -> Option<HttpCors> {
    all.iter()
        .filter(|one| path.starts_with(&one.prefix))
        .max_by_key(|one| one.prefix.len())
        .map(|one| HttpCors {
            origins: one.origins.clone(),
            headers: one.headers.clone(),
            expose: one.expose.clone(),
            max_age: one.max_age,
        })
}

impl HttpCors {
    /// What `Access-Control-Allow-Origin` says to a page of `origin`; `None` when it may not call.
    #[must_use]
    pub fn allows(&self, origin: &str) -> Option<String> {
        if self.any_origin() {
            return Some(ANY.to_owned());
        }
        self.origins
            .iter()
            .any(|own| own.eq_ignore_ascii_case(origin))
            .then(|| origin.to_owned())
    }

    /// Whether the answer is the same for every site.
    #[must_use]
    pub fn any_origin(&self) -> bool {
        self.origins.iter().any(|origin| origin == ANY)
    }

    /// Seconds a browser remembers the preflight.
    #[must_use]
    pub fn max_age_secs(&self) -> u32 {
        self.max_age.unwrap_or(MAX_AGE_SECS)
    }

    /// What is wrong with it, each a sentence.
    pub(crate) fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.origins.is_empty() {
            out.push(
                "The trigger's cors.origins is empty. Name the sites whose pages may call, or \"*\" for any."
                    .to_owned(),
            );
        }
        if self.any_origin() && self.origins.len() > 1 {
            out.push(
                "The trigger's cors.origins has \"*\" and other sites. \"*\" is every site already: keep one."
                    .to_owned(),
            );
        }
        for origin in self.origins.iter().filter(|origin| *origin != ANY) {
            if !is_origin(origin) {
                out.push(format!(
                    "The trigger's cors.origins has \"{origin}\". An origin is a scheme and a host, with no path: https://app.example.com."
                ));
            }
        }
        let headers = self.headers.iter().flatten().chain(&self.expose);
        for name in headers.filter(|name| *name != ANY && !is_header(name)) {
            out.push(format!(
                "The trigger's cors names the header \"{name}\", which is not a header's name."
            ));
        }
        out
    }
}

/// What is wrong with a trigger's `fromAnySite`: nobody signs in on such a route, and nothing of
/// it may lean on a cookie the run never gets.
pub(crate) fn any_site_problems(http: &HttpTrigger) -> Vec<String> {
    if !http.from_any_site {
        return Vec::new();
    }
    let mut out = Vec::new();
    if http.auth.is_some() {
        out.push(
            "The trigger has \"fromAnySite\", whose requests may come from any site, and \"auth\". Take \"auth\" out, and check in the workflow what the other site sent."
                .to_owned(),
        );
    }
    let own_cookie = http.idempotency.as_ref().and_then(|i| i.cookie.as_ref());
    if own_cookie.is_some() {
        out.push(
            "The trigger has \"fromAnySite\", which hides the cookies, and \"idempotency.cookie\", which reads one. Keep one."
                .to_owned(),
        );
    }
    if http.routes().all(|(method, _)| method == HttpMethod::Get) {
        out.push(
            "The trigger has \"fromAnySite\", and a GET is taken from any site already. Take it out."
                .to_owned(),
        );
    }
    out
}

/// `scheme://host[:port]`, as a browser writes it in `Origin`.
fn is_origin(text: &str) -> bool {
    text.split_once("://").is_some_and(|(scheme, host)| {
        !scheme.is_empty()
            && !host.is_empty()
            && !host.contains(['/', '?', '#', '@', '*', '$'])
            && !host.contains(char::is_whitespace)
    })
}

fn is_header(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(origins: &[&str]) -> HttpCors {
        HttpCors {
            origins: origins.iter().map(ToString::to_string).collect(),
            ..HttpCors::default()
        }
    }

    #[test]
    fn a_site_is_allowed_by_its_exact_origin_or_by_any() {
        let own = of(&["https://app.example.com"]);
        assert_eq!(
            own.allows("https://app.example.com").as_deref(),
            Some("https://app.example.com")
        );
        for other in [
            "https://app.example.com.evil.io",
            "http://app.example.com",
            "null",
            "",
        ] {
            assert_eq!(own.allows(other), None, "{other}");
        }
        assert_eq!(of(&["*"]).allows("null").as_deref(), Some("*"));
    }

    #[test]
    fn what_is_not_an_origin_is_told() {
        for right in ["*", "http://localhost:3000"] {
            assert_eq!(of(&[right]).problems().len(), 0, "{right}");
        }
        for wrong in [
            "app.example.com",
            "https://app.example.com/",
            "https://*.example.com",
            "https://${env.SITE}",
        ] {
            assert_eq!(of(&[wrong]).problems().len(), 1, "{wrong}");
        }
        assert_eq!(of(&[]).problems().len(), 1);
        assert_eq!(of(&["*", "https://a.io"]).problems().len(), 1);
    }

    #[test]
    fn the_longest_prefix_wins() {
        let all = ["/", "/api/"].map(|prefix| CorsOfPrefix {
            prefix: prefix.to_owned(),
            origins: of(&[if prefix == "/" { "https://a.io" } else { "*" }]).origins,
            ..CorsOfPrefix::default()
        });
        assert_eq!(cors_for(&all, "/api/v1/runs"), Some(of(&["*"])));
        assert_eq!(cors_for(&all, "/other"), Some(of(&["https://a.io"])));
        assert_eq!(cors_for(&all[1..], "/other"), None);
    }
}
