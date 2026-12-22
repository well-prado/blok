//! A signed webhook runs once per delivery. A request whose signature checks out can still be a
//! copy an attacker captured and sends again (inside the 5-minute window of `standard` and
//! `stripe`, forever for `github` and `hmac`, which sign no time). The delivery's own id, or the
//! signature itself, names it in the idempotency store; a copy of a delivery that already
//! succeeded gets `200 {"status": "duplicate"}` and runs nothing.
//!
//! Only a success is remembered: a delivery that failed is released, so the provider's retry
//! (which carries the same id) runs again, as Standard Webhooks, Svix and GitHub expect.

use std::future::Future;

use blok_domain::SignatureScheme;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::handler::{AnswerOptions, HttpAnswer, HttpBinding, HttpRequest};
use crate::idempotency::{IdempotencyKeys, KeySlot, REPLAYED_HEADER};

/// How long a delivery that succeeded is remembered.
const REMEMBER_MS: u64 = 7 * 24 * 60 * 60 * 1000;
/// How long a delivery in flight holds its slot, so a crash mid-run does not block the retry.
const IN_FLIGHT_MS: u64 = 5 * 60 * 1000;

const PENDING: &str = r#"{"state":"pending"}"#;
const DONE: &str = r#"{"state":"done"}"#;

/// The delivery `request` carries, on a signed route with a store and no `idempotency` of its own.
pub(crate) fn delivery<'a>(
    binding: &HttpBinding,
    request: &HttpRequest,
    options: &'a AnswerOptions,
) -> Option<Delivery<'a>> {
    let sig = binding.signature.as_ref()?;
    if binding.idempotency.is_some() {
        return None;
    }
    let keys = options.idempotency.as_deref()?;
    let first = |name: &str| request.headers.get(name).and_then(|h| h.first());
    let key = match sig.scheme {
        SignatureScheme::Standard => first("webhook-id").map(|id| format!("id:{id}")),
        SignatureScheme::Github => first("x-github-delivery").map(|id| format!("id:{id}")),
        SignatureScheme::Stripe => first("stripe-signature").map(digest),
        SignatureScheme::Blok => first("x-blok-delivery").map(|id| format!("id:{id}")),
        SignatureScheme::Hmac => sig
            .header
            .as_deref()
            .and_then(|h| first(&h.to_ascii_lowercase()))
            .map(digest),
        // The header is the same on every delivery: it names none, and the body's id is the run's to check.
        SignatureScheme::Token => None,
    }?;
    Some(Delivery {
        keys,
        options,
        slot: KeySlot {
            workflow: binding.workflow_id.clone(),
            route: format!("webhook {} {}", binding.method.as_str(), binding.path),
            key,
        },
    })
}

fn digest(signature: &str) -> String {
    use std::fmt::Write as _;
    Sha256::digest(signature.as_bytes())
        .iter()
        .fold(String::from("sig:"), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

/// One delivery on its way through the store.
pub(crate) struct Delivery<'a> {
    keys: &'a dyn IdempotencyKeys,
    options: &'a AnswerOptions,
    slot: KeySlot,
}

impl Delivery<'_> {
    /// Runs `run` unless this delivery already succeeded (or runs now on another request).
    /// A store that fails leaves the request to run, as it would without this guard.
    pub(crate) async fn once<F, Fut>(self, run: F) -> HttpAnswer
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = HttpAnswer>,
    {
        let now = self.options.clock.now_ms();
        match self.keys.claim(&self.slot, PENDING, now).await {
            Ok(None) => {}
            Ok(Some(held)) if is_done(&held) => return duplicate(),
            Ok(Some(_)) => return in_flight(),
            Err(err) => {
                self.log(&err.message);
                return run().await;
            }
        }
        let leased = now.saturating_add(IN_FLIGHT_MS);
        if let Err(err) = self.keys.settle(&self.slot, PENDING, PENDING, leased).await {
            self.log(&err.message);
        }
        let ans = run().await;
        let outcome = if (200..300).contains(&ans.status) {
            let until = self.options.clock.now_ms().saturating_add(REMEMBER_MS);
            self.keys
                .settle(&self.slot, PENDING, DONE, until)
                .await
                .map(|_| ())
        } else {
            self.keys.release(&self.slot, PENDING).await.map(|_| ())
        };
        if let Err(err) = outcome {
            self.log(&err.message);
        }
        ans
    }

    fn log(&self, why: &str) {
        self.options.log.error(&format!(
            "{} could not record webhook delivery {}: {why}",
            self.slot.workflow, self.slot.key
        ));
    }
}

/// A store may hand the record back reformatted, so it is read, not compared as text.
fn is_done(held: &str) -> bool {
    serde_json::from_str::<Value>(held).is_ok_and(|v| v["state"] == "done")
}

fn duplicate() -> HttpAnswer {
    let body: Value =
        json!({ "status": "duplicate", "message": "This delivery was already processed." });
    let mut ans = HttpAnswer::json(200, body);
    ans.headers
        .push((REPLAYED_HEADER.to_owned(), "true".to_owned()));
    ans
}

fn in_flight() -> HttpAnswer {
    HttpAnswer::json(
        409,
        json!({ "error": "delivery_in_progress", "message": "This delivery is being processed; try again later." }),
    )
}
