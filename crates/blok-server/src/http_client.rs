//! The reqwest adapter of the engine's `HttpClient` port, for `http/request@1`.

use std::time::Duration;

use async_trait::async_trait;
use blok_engine::{HttpCall, HttpClient, HttpFault, HttpReply};

/// A response body past this is dropped as lost, so one call cannot fill the server's memory.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// One pooled client for every `http/request@1` step. Redirects are followed, and reqwest drops
/// `authorization` when one leaves for another host.
#[derive(Debug, Clone, Default)]
pub struct ReqwestHttpClient {
    client: reqwest::Client,
}

impl ReqwestHttpClient {
    pub fn new() -> Self {
        Self::default()
    }
}

#[async_trait]
impl HttpClient for ReqwestHttpClient {
    async fn send(&self, call: HttpCall) -> Result<HttpReply, HttpFault> {
        let method = reqwest::Method::from_bytes(call.method.as_bytes())
            .map_err(|e| HttpFault::NotSent(e.to_string()))?;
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
    if e.is_builder() || e.is_connect() {
        HttpFault::NotSent(e.to_string())
    } else {
        HttpFault::Lost(e.to_string())
    }
}
