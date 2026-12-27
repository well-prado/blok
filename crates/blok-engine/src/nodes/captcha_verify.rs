//! `captcha/verify@1`: asks the captcha's provider whether what its widget answered came from a
//! person, for a public route (`"token": "${request.captcha}"` behind a trigger's `form`).
//!
//! Turnstile and hCaptcha take the same request, a form with the connection's `secret` and the
//! `token`; a connection's own `verifyUrl` names another service that takes it. A provider takes a
//! token once, so nothing here is tried again: the person's next try carries a new one.

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, NodeContract};
use serde_json::{Value, json};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::ports::{HttpCall, HttpClient, NodeHandler};
use crate::stdlib::{contract as parse, opt_text, text};

pub const ID: &str = "captcha/verify@1";
pub const CODE_REFUSED: &str = "captcha_refused";
pub const CODE_UNAVAILABLE: &str = "captcha_unavailable";
/// The connection that holds the provider's `secret`.
const CAPTCHA: &str = "captcha";
const TIMEOUT_MS: u64 = 10_000;
const MAX_ANSWER: u64 = 64 * 1024;

/// Input `{token, provider?, ip?}` and connection `captcha`; output `{hostname}`.
pub fn contract() -> NodeContract {
    parse(
        ID,
        json!({
            "description": "Checks a captcha's answer with its provider (Turnstile, hCaptcha), and fails when a person did not give it.",
            "input": { "type": "object", "additionalProperties": false, "required": ["token"],
                "properties": {
                    "token": { "type": "string", "description": "What the widget answered: ${request.captcha} behind a form. Empty is refused." },
                    "provider": { "type": "string", "enum": ["turnstile", "hcaptcha"], "default": "turnstile" },
                    "ip": { "type": "string", "description": "The caller's address (${request.ip}), which the provider may weigh." }
                } },
            "output": { "type": "object", "additionalProperties": false, "required": ["hostname"],
                "properties": {
                    "hostname": { "type": ["string", "null"], "description": "The site where the widget was answered, when the provider says." }
                } },
            "connections": { "captcha": { "provider": "captcha" } },
            "effects": ["http.read"],
            "errors": [CODE_REFUSED, CODE_UNAVAILABLE],
            "errorMeanings": {
                "captcha_refused": "No answer, a wrong or old one, or one used before: ask the person to try again.",
                "captcha_unavailable": "The provider did not answer, or refused the connection's `secret`."
            }
        }),
    )
}

/// Registered when the engine has an HTTP client (`blokctl dev` and `serve` give one).
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    Some(Arc::new(VerifyNode {
        contract: contract(),
        client: Arc::clone(deps.http.as_ref()?),
    }))
}

struct VerifyNode {
    contract: NodeContract,
    client: Arc<dyn HttpClient>,
}

#[async_trait]
impl NodeHandler for VerifyNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let token = text(&input, "token").trim();
        if token.is_empty() {
            return Err(refused("Answer the check against robots."));
        }
        let fields = ctx.connections.get(CAPTCHA);
        let field = |name: &str| {
            let value = fields.and_then(|f| f.get(name)).map(String::as_str);
            value.filter(|v| !v.is_empty())
        };
        let Some(secret) = field("secret") else {
            return Err(unavailable("The connection \"captcha\" has no `secret`."));
        };
        let url = field("verifyUrl").unwrap_or_else(|| match opt_text(&input, "provider") {
            Some("hcaptcha") => "https://api.hcaptcha.com/siteverify",
            _ => "https://challenges.cloudflare.com/turnstile/v0/siteverify",
        });
        let mut body = format!("secret={}&response={}", escaped(secret), escaped(token));
        if let Some(ip) = opt_text(&input, "ip") {
            body.push_str("&remoteip=");
            body.push_str(&escaped(ip));
        }
        let kind = "application/x-www-form-urlencoded";
        let call = HttpCall {
            method: "POST".to_owned(),
            url: url.to_owned(),
            query: Vec::new(),
            secret_query: Vec::new(),
            headers: vec![("content-type".to_owned(), kind.to_owned())],
            secret_headers: Vec::new(),
            body: Some(body.into_bytes()),
            timeout_ms: TIMEOUT_MS,
            keep_redirect: true,
            max_bytes: Some(MAX_ANSWER),
        };
        let Ok(reply) = self.client.send(call).await else {
            return Err(unavailable("The captcha's provider did not answer."));
        };
        let said: Value = serde_json::from_slice(&reply.body).unwrap_or_default();
        match said["success"].as_bool() {
            Some(true) => Ok(json!({ "hostname": said["hostname"].as_str() })),
            Some(false) if !secret_refused(&said) => {
                Err(refused("The check against robots did not pass. Try again."))
            }
            Some(false) => Err(unavailable(
                "The provider refused the connection's `secret`.",
            )),
            None => {
                let why = format!("The captcha's provider answered HTTP {}.", reply.status);
                Err(unavailable(&why))
            }
        }
    }
}

/// Whether the provider refused the app's own key, and not the person's answer.
fn secret_refused(said: &Value) -> bool {
    let codes = said["error-codes"].as_array().into_iter().flatten();
    codes
        .filter_map(Value::as_str)
        .any(|code| code.contains("secret") || code.contains("sitekey"))
}

/// `text` in a form's body.
fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(char::from(b));
        } else {
            out.push('%');
            for half in [b >> 4, b & 15] {
                out.push(char::from(b"0123456789ABCDEF"[usize::from(half)]));
            }
        }
    }
    out
}

fn refused(why: &str) -> BlokError {
    BlokError::new(CODE_REFUSED, why, ID, ErrorCategory::Validation)
}

fn unavailable(why: &str) -> BlokError {
    BlokError::new(CODE_UNAVAILABLE, why, ID, ErrorCategory::Dependency)
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use super::*;
    use crate::ports::{HttpFault, HttpReply, NoopLogger};

    struct Fake {
        sent: Mutex<Vec<HttpCall>>,
        answer: Option<&'static str>,
    }

    #[async_trait]
    impl HttpClient for Fake {
        async fn send(&self, call: HttpCall) -> Result<HttpReply, HttpFault> {
            let _ = self.sent.lock().map(|mut s| s.push(call));
            let body = self.answer.ok_or(HttpFault::Lost("reset".to_owned()))?;
            Ok(HttpReply {
                status: 200,
                headers: Vec::new(),
                body: body.as_bytes().to_vec(),
            })
        }
    }

    async fn verify(token: &str, answer: Option<&'static str>) -> (String, Vec<HttpCall>) {
        let client = Arc::new(Fake {
            sent: Mutex::new(Vec::new()),
            answer,
        });
        let node = VerifyNode {
            contract: contract(),
            client: Arc::clone(&client) as Arc<dyn HttpClient>,
        };
        let mut ctx = NodeContext::new(contract(), Arc::new(NoopLogger));
        let secret = BTreeMap::from([("secret".to_owned(), "s&1".to_owned())]);
        ctx.connections.insert(CAPTCHA.to_owned(), secret);
        let input = json!({ "token": token, "ip": "203.0.113.9" });
        let said = match node.run(input, &ctx).await {
            Ok(out) => out.to_string(),
            Err(err) => err.code,
        };
        let sent = client.sent.lock().map(|s| s.clone()).unwrap_or_default();
        (said, sent)
    }

    #[tokio::test]
    async fn only_what_the_provider_accepts_passes() {
        let yes = Some(r#"{"success":true,"hostname":"shop.test"}"#);
        let (said, sent) = verify("t=1", yes).await;
        assert_eq!(said, r#"{"hostname":"shop.test"}"#);
        let body = String::from_utf8_lossy(sent[0].body.as_deref().unwrap_or_default());
        assert_eq!(body, "secret=s%261&response=t%3D1&remoteip=203.0.113.9");
        assert!(
            sent[0]
                .url
                .starts_with("https://challenges.cloudflare.com/")
        );

        let (said, sent) = verify(" ", yes).await;
        assert_eq!((said.as_str(), sent.len()), (CODE_REFUSED, 0));
        let old = r#"{"success":false,"error-codes":["timeout-or-duplicate"]}"#;
        assert_eq!(verify("t", Some(old)).await.0, CODE_REFUSED);
        let key = r#"{"success":false,"error-codes":["invalid-input-secret"]}"#;
        assert_eq!(verify("t", Some(key)).await.0, CODE_UNAVAILABLE);
        assert_eq!(verify("t", Some("<html>")).await.0, CODE_UNAVAILABLE);
        assert_eq!(verify("t", None).await.0, CODE_UNAVAILABLE);
    }
}
