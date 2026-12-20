//! The reqwest adapter of the engine's `HttpClient` port, for `http/request@1`.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use blok_engine::{HttpCall, HttpClient, HttpFault, HttpReply};

use crate::outbound::{GuardedResolver, OutboundGuard};

/// A response body past this is dropped as lost, so one call cannot fill the server's memory.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// Redirects a request follows before it fails, as reqwest's own default.
const MAX_REDIRECTS: usize = 10;

/// One pooled client for every `http/request@1` step. Redirects are followed, and reqwest drops
/// `authorization` when one leaves for another host. A guarded client (`blokctl serve`) refuses
/// the server's own network unless the project names the host as a service (`outbound`).
#[derive(Debug, Clone, Default)]
pub struct ReqwestHttpClient {
    client: reqwest::Client,
    guard: Option<OutboundGuard>,
}

impl ReqwestHttpClient {
    /// A client that sends anywhere (`blokctl dev`, tests).
    pub fn new() -> Self {
        Self::default()
    }

    /// A client that refuses loopback, private, link-local and metadata addresses, in the URL,
    /// in what DNS answers and on every redirect, except for the hosts `guard` trusts.
    pub fn guarded(guard: OutboundGuard) -> Self {
        let hop_guard = guard.clone();
        let redirects = reqwest::redirect::Policy::custom(move |attempt| {
            if attempt.previous().len() >= MAX_REDIRECTS {
                return attempt.error("too many redirects");
            }
            match hop_guard.refuse_url(attempt.url()) {
                Some(why) => attempt.error(why),
                None => attempt.follow(),
            }
        });
        let client = reqwest::Client::builder()
            .redirect(redirects)
            .dns_resolver(Arc::new(GuardedResolver {
                guard: guard.clone(),
            }))
            .build()
            .unwrap_or_default();
        Self {
            client,
            guard: Some(guard),
        }
    }
}

#[async_trait]
impl HttpClient for ReqwestHttpClient {
    async fn send(&self, call: HttpCall) -> Result<HttpReply, HttpFault> {
        let method = reqwest::Method::from_bytes(call.method.as_bytes())
            .map_err(|e| HttpFault::NotSent(e.to_string()))?;
        if let (Some(guard), Ok(url)) = (&self.guard, reqwest::Url::parse(&call.url))
            && let Some(why) = guard.refuse_url(&url)
        {
            return Err(HttpFault::Refused(why));
        }
        let mut req = self
            .client
            .request(method, &call.url)
            .timeout(Duration::from_millis(call.timeout_ms));
        if !call.query.is_empty() {
            req = req.query(&call.query);
        }
        for (name, value) in &call.headers {
            req = req.header(name, value);
        }
        if let Some(body) = call.body {
            req = req.body(body);
        }
        let mut res = req.send().await.map_err(|e| fault(&e))?;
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
            .map_err(|e| HttpFault::Lost(e.to_string()))?
        {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(HttpFault::Lost(format!(
                    "response body over {MAX_BODY_BYTES} bytes"
                )));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(HttpReply {
            status,
            headers,
            body,
        })
    }
}

/// A request that failed to build or to connect never reached the receiver; any later failure
/// may have.
fn fault(e: &reqwest::Error) -> HttpFault {
    if refused_by_guard(e) {
        HttpFault::Refused(chain(e))
    } else if e.is_builder() || e.is_connect() {
        HttpFault::NotSent(e.to_string())
    } else {
        HttpFault::Lost(e.to_string())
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
