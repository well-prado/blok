//! The reqwest adapter of the engine's `HttpClient` port, for `http/request@1`.

use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use blok_engine::{HttpCall, HttpClient, HttpFault, HttpReply, freeze};

use crate::outbound::{GuardedResolver, OutboundGuard};
use crate::trust::{advice, with_extra_roots};

/// A response body past this is dropped as lost, so one call cannot fill the server's memory.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Redirects a request follows before it fails, as reqwest's own default.
const MAX_REDIRECTS: usize = 10;

/// One pooled client for every `http/request@1` step. Redirects are followed, and reqwest drops
/// `authorization` when one leaves for another host. A guarded client (`blokctl serve`) refuses
/// the server's own network unless the project names the host as a service (`outbound`).
///
/// A thaw replaces the client (BLOK-241): its idle connections may be gone without a word, and a
/// request sent on one would hang, or fail as one that may have been received.
#[derive(Debug, Clone)]
pub struct ReqwestHttpClient {
    /// The thaw the client was made after, and the client.
    client: Arc<RwLock<(u64, reqwest::Client)>>,
    guard: Option<OutboundGuard>,
    /// An `HTTP(S)_PROXY` or `ALL_PROXY` sends the calls: the proxy resolves each name, so the
    /// guard resolves it here first and follows redirects itself, hop by hop (BLOK-175).
    proxied: bool,
}

impl Default for ReqwestHttpClient {
    fn default() -> Self {
        Self::new()
    }
}

impl ReqwestHttpClient {
    /// A client that sends anywhere (`blokctl dev`, tests).
    pub fn new() -> Self {
        let made = Self {
            client: Arc::default(),
            guard: None,
            proxied: false,
        };
        made.replace(freeze().thaws());
        made
    }

    /// A client that refuses loopback, private, link-local and metadata addresses, in the URL,
    /// in what DNS answers and on every redirect, except for the hosts `guard` trusts.
    pub fn guarded(guard: OutboundGuard) -> Self {
        Self::guarded_with(guard, proxy_configured(|name| std::env::var(name).ok()))
    }

    fn guarded_with(guard: OutboundGuard, proxied: bool) -> Self {
        let made = Self {
            client: Arc::default(),
            guard: Some(guard),
            proxied,
        };
        made.replace(freeze().thaws());
        made
    }

    /// The client to send with now.
    fn current(&self) -> reqwest::Client {
        let thaws = freeze().thaws();
        {
            let held = self.client.read().unwrap_or_else(PoisonError::into_inner);
            if held.0 == thaws {
                return held.1.clone();
            }
        }
        self.replace(thaws)
    }

    fn replace(&self, thaws: u64) -> reqwest::Client {
        let fresh = match &self.guard {
            Some(guard) => guarded_client(guard),
            None => with_extra_roots(reqwest::Client::builder())
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .unwrap_or_default(),
        };
        let mut held = self.client.write().unwrap_or_else(PoisonError::into_inner);
        *held = (thaws, fresh.clone());
        fresh
    }

    /// Refuses `url` when its host is internal: as written, and, behind a proxy, as DNS answers
    /// it here (the proxy would resolve it out of the guard's sight).
    async fn refuse(&self, url: &reqwest::Url) -> Option<String> {
        let guard = self.guard.as_ref()?;
        if let Some(why) = guard.refuse_url(url) {
            return Some(why);
        }
        if self.proxied {
            return guard.refuse_by_dns(url).await;
        }
        None
    }

    fn request(
        &self,
        method: reqwest::Method,
        url: reqwest::Url,
        call: &HttpCall,
    ) -> RequestBuilder {
        let mut req = self
            .current()
            .request(method, url)
            .timeout(Duration::from_millis(call.timeout_ms));
        for (name, value) in &call.headers {
            req = req.header(name, value);
        }
        req
    }

    /// Follows redirects here, as reqwest would: 303 (and 301/302 after a POST) turns into a GET
    /// without its body, and a hop to another host drops the credentials. Hop by hop, so a
    /// guarded call checks each one (behind a proxy, its name as DNS answers it; BLOK-175), and a
    /// failure after the first answer is known for one the first receiver may have acted on
    /// (BLOK-263).
    async fn send_hops(
        &self,
        method: reqwest::Method,
        mut url: reqwest::Url,
        call: &HttpCall,
    ) -> Result<reqwest::Response, HttpFault> {
        let (mut method, mut body, mut call) = (method, call.body.clone(), call.clone());
        for hop in 0..=MAX_REDIRECTS {
            if let Some(why) = self.refuse(&url).await {
                return Err(HttpFault::Refused(why));
            }
            let mut req = self.request(method.clone(), url.clone(), &call);
            if let Some(body) = &body {
                req = req.body(body.clone());
            }
            let res = req.send().await.map_err(|e| after_hops(fault(e), hop))?;
            let next = redirect_to(&res, &url).filter(|_| !call.keep_redirect);
            let Some(next) = next else {
                return Ok(res);
            };
            let status = res.status().as_u16();
            if status == 303 || (matches!(status, 301 | 302) && method == reqwest::Method::POST) {
                (method, body) = (reqwest::Method::GET, None);
            }
            if next.host_str() != url.host_str()
                || next.port_or_known_default() != url.port_or_known_default()
            {
                let ours = std::mem::take(&mut call.secret_headers);
                let secret = |name: &str| ours.iter().any(|s| s.eq_ignore_ascii_case(name));
                call.headers
                    .retain(|(name, _)| !is_credential(name) && !secret(name));
            }
            url = next;
        }
        // Every hop was answered: the first receiver had the request.
        Err(HttpFault::Lost("too many redirects".to_owned()))
    }
}

/// A client that refuses internal addresses in what DNS answers; `send_hops` follows the
/// redirects and checks each hop.
fn guarded_client(guard: &OutboundGuard) -> reqwest::Client {
    with_extra_roots(reqwest::Client::builder())
        .redirect(reqwest::redirect::Policy::none())
        .dns_resolver(Arc::new(GuardedResolver {
            guard: guard.clone(),
        }))
        .build()
        .unwrap_or_default()
}

type RequestBuilder = reqwest::RequestBuilder;

/// Whether the environment names a proxy reqwest sends through (it reads these names itself).
fn proxy_configured(var: impl Fn(&str) -> Option<String>) -> bool {
    [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .any(|name| var(name).is_some_and(|v| !v.trim().is_empty()))
}

/// The next hop of a redirect answer, resolved against `url`.
fn redirect_to(res: &reqwest::Response, url: &reqwest::Url) -> Option<reqwest::Url> {
    if !res.status().is_redirection() {
        return None;
    }
    let location = res
        .headers()
        .get(reqwest::header::LOCATION)?
        .to_str()
        .ok()?;
    url.join(location).ok()
}

fn is_credential(name: &str) -> bool {
    ["authorization", "cookie", "proxy-authorization"]
        .iter()
        .any(|c| name.eq_ignore_ascii_case(c))
}

#[async_trait]
impl HttpClient for ReqwestHttpClient {
    async fn send(&self, call: HttpCall) -> Result<HttpReply, HttpFault> {
        let method = reqwest::Method::from_bytes(call.method.as_bytes())
            .map_err(|e| HttpFault::NotSent(e.to_string()))?;
        let mut url =
            reqwest::Url::parse(&call.url).map_err(|e| HttpFault::NotSent(e.to_string()))?;
        if !call.query.is_empty() {
            url.query_pairs_mut().extend_pairs(&call.query);
        }
        add_keys(&mut url, &call.secret_query);
        let res = self.send_hops(method, url, &call).await?;
        read(res, call.max_bytes).await
    }
}

/// Puts the connection's keys in the query, each in place of a pair of its name: the link to a
/// next page, as a step reads it, has `[REDACTED]` there.
fn add_keys(url: &mut reqwest::Url, keys: &[(String, String)]) {
    let ours = |name: &str| keys.iter().any(|(key, _)| key == name);
    if url.query_pairs().any(|(name, _)| ours(&name)) {
        let others: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(name, _)| !ours(name))
            .map(|(name, value)| (name.into_owned(), value.into_owned()))
            .collect();
        url.query_pairs_mut().clear().extend_pairs(others);
    }
    if !keys.is_empty() {
        url.query_pairs_mut().extend_pairs(keys);
    }
}

async fn read(mut res: reqwest::Response, max: Option<u64>) -> Result<HttpReply, HttpFault> {
    let limit = max.map_or(MAX_BODY_BYTES, |max| {
        usize::try_from(max).map_or(MAX_BODY_BYTES, |max| max.min(MAX_BODY_BYTES))
    });
    let status = res.status().as_u16();
    let headers = res
        .headers()
        .iter()
        .map(|(k, v)| {
            (
                k.as_str().to_owned(),
                String::from_utf8_lossy(v.as_bytes()).into_owned(),
            )
        })
        .collect();
    let mut body = Vec::new();
    while let Some(chunk) = res
        .chunk()
        .await
        .map_err(|e| HttpFault::Lost(chain(&e.without_url())))?
    {
        if body.len() + chunk.len() > limit {
            return Err(match max {
                Some(_) => HttpFault::TooLarge(limit as u64),
                None => HttpFault::Lost(format!("response body over {limit} bytes")),
            });
        }
        body.extend_from_slice(&chunk);
    }
    Ok(HttpReply {
        status,
        headers,
        body,
    })
}

/// A request that failed to build or to connect never reached the receiver; any later failure
/// may have. The text names the host and the path, never the query: a key may be in it, and an
/// error goes to logs, traces and the run (BLOK-484).
fn fault(e: reqwest::Error) -> HttpFault {
    let to = e.url().map(place).unwrap_or_default();
    let e = e.without_url();
    let refused = refused_by_guard(&e);
    let unsent = e.is_builder() || e.is_connect();
    let why = format!("{}{to}", chain(&e));
    if refused {
        HttpFault::Refused(why)
    } else if unsent {
        HttpFault::NotSent(match advice(&why) {
            Some(advice) => format!("{why} ({advice})"),
            None => why,
        })
    } else {
        HttpFault::Lost(why)
    }
}

/// ` (https://api.example.com/v1/items)`: where a request went, without its query or a password.
fn place(url: &reqwest::Url) -> String {
    let host = url.host_str().unwrap_or_default();
    let port = url.port().map(|p| format!(":{p}")).unwrap_or_default();
    format!(" ({}://{host}{port}{})", url.scheme(), url.path())
}

/// A hop that could not connect after a redirect is not "never sent": the first receiver answered
/// the request (a POST answered 303 was taken), so it may have acted (BLOK-263).
fn after_hops(fault: HttpFault, hops: usize) -> HttpFault {
    match fault {
        HttpFault::NotSent(why) if hops > 0 => HttpFault::Lost(why),
        other => other,
    }
}

/// A DNS answer or a redirect the guard refused: the request never left.
fn refused_by_guard(e: &reqwest::Error) -> bool {
    (e.is_connect() || e.is_redirect()) && chain(e).contains("inside the server's own network")
}

fn chain(e: &dyn std::error::Error) -> String {
    let mut text = e.to_string();
    let mut source = e.source();
    while let Some(inner) = source {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proxy_in_the_environment_is_seen() {
        let env = |pairs: &'static [(&'static str, &'static str)]| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        assert!(proxy_configured(env(&[(
            "HTTPS_PROXY",
            "http://proxy:3128"
        )])));
        assert!(proxy_configured(env(&[("all_proxy", "socks5://p:1080")])));
        assert!(!proxy_configured(env(&[("HTTPS_PROXY", " ")])));
        assert!(!proxy_configured(env(&[("NO_PROXY", "localhost")])));
    }

    /// BLOK-175: behind a proxy, a guarded call to a name that resolves inside is refused here,
    /// before the proxy resolves it out of the guard's sight.
    #[tokio::test]
    async fn behind_a_proxy_a_name_resolving_inside_is_refused() {
        let client = ReqwestHttpClient::guarded_with(OutboundGuard::default(), true);
        let call = HttpCall {
            method: "GET".to_owned(),
            url: "http://localhost:9/metadata".to_owned(),
            query: vec![],
            secret_query: vec![],
            headers: vec![],
            secret_headers: vec![],
            body: None,
            timeout_ms: 1_000,
            keep_redirect: false,
            max_bytes: None,
        };
        let refused = client.send(call).await;
        assert!(matches!(refused, Err(HttpFault::Refused(_))), "{refused:?}");
    }
}
