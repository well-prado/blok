//! Why a caller may not use the server or a tool, as JSON-RPC says it and, when blok.json `mcp`
//! names `auth` or `resourceMetadata`, as the MCP authorization spec wants it over HTTP: a 401 or
//! 403 whose `WWW-Authenticate` tells the client where to sign in.

use axum::Json;
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use blok_domain::{AuthPolicy, McpServerConfig};
use blok_http::CredentialError;
use serde_json::Value;

use super::rpc_error;

/// No run starts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Refusal {
    status: StatusCode,
    code: i64,
    message: String,
    /// The `error` of RFC 6750, when a credential came and is not enough.
    error: Option<&'static str>,
    scopes: Vec<String>,
}

impl Refusal {
    /// Nobody signed in; `sent` when there was a credential nothing knows.
    pub(super) fn unauthenticated(policy: &AuthPolicy, sent: bool) -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: -32001,
            message: "Authentication is required.".to_owned(),
            error: sent.then_some("invalid_token"),
            scopes: policy.scopes.clone(),
        }
    }

    /// The credential that `auth.verify` did not accept.
    pub(super) fn unverified(why: &CredentialError, policy: &AuthPolicy) -> Self {
        match why {
            CredentialError::Refused(_) => Self {
                message: "The credential was refused.".to_owned(),
                ..Self::unauthenticated(policy, true)
            },
            CredentialError::Unavailable => Self {
                status: StatusCode::SERVICE_UNAVAILABLE,
                code: -32004,
                message: "The credential could not be checked. Try again.".to_owned(),
                error: None,
                scopes: Vec::new(),
            },
        }
    }

    pub(super) fn role(what: &str) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code: -32003,
            message: format!("Insufficient role for this {what}."),
            error: None,
            scopes: Vec::new(),
        }
    }

    /// A new sign-in that asks for `scopes` would do.
    pub(super) fn scope(what: &str, scopes: &[String]) -> Self {
        Self {
            message: format!("Insufficient scope for this {what}."),
            error: Some("insufficient_scope"),
            scopes: scopes.to_vec(),
            ..Self::role(what)
        }
    }

    pub(super) fn rpc(&self, id: &Value) -> Value {
        rpc_error(id, self.code, &self.message)
    }

    /// The answer to the message `id`, asked `at` this address.
    pub(super) fn response(
        &self,
        id: &Value,
        config: &McpServerConfig,
        at: (&Uri, &HeaderMap),
    ) -> Response {
        let body = Json(self.rpc(id));
        if !config.refuses_by_status() {
            return body.into_response();
        }
        let mut res = (self.status, body).into_response();
        let challenged = self.status == StatusCode::UNAUTHORIZED || self.error.is_some();
        if challenged && let Ok(value) = HeaderValue::from_str(&self.challenge(config, at)) {
            res.headers_mut().insert(header::WWW_AUTHENTICATE, value);
        }
        res
    }

    fn challenge(&self, config: &McpServerConfig, at: (&Uri, &HeaderMap)) -> String {
        let metadata = config
            .resource_metadata
            .as_ref()
            .map(|url| match url.strip_prefix('/') {
                Some(_) => format!("{}{url}", origin(at)),
                None => url.clone(),
            });
        let scope = (!self.scopes.is_empty()).then(|| self.scopes.join(" "));
        let params: Vec<String> = [
            ("error", self.error.map(str::to_owned)),
            ("scope", scope),
            ("resource_metadata", metadata),
        ]
        .into_iter()
        .filter_map(|(name, value)| Some(format!("{name}=\"{}\"", value?.replace(['"', '\\'], ""))))
        .collect();
        format!("Bearer {}", params.join(", "))
            .trim_end()
            .to_owned()
    }
}

/// `https://app.example`, where the client says it called.
fn origin((uri, headers): (&Uri, &HeaderMap)) -> String {
    let text = |name| {
        headers
            .get(name)
            .and_then(|v: &HeaderValue| v.to_str().ok())
    };
    let host = text(header::HOST)
        .or_else(|| uri.authority().map(axum::http::uri::Authority::as_str))
        .unwrap_or("localhost");
    let proto = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|list| list.split(',').next())
        .map(str::trim);
    let scheme = if proto == Some("https") {
        "https"
    } else {
        "http"
    };
    format!("{scheme}://{host}")
}
