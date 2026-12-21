//! What the guards of http routes answered before a run (ADR 0028): retries replayed from the store,
//! keys in use or reused, callers over their limit and webhooks with a bad signature. Counted in
//! this process per route, so a retry storm or abuse of a payment route shows on `/metrics`; the
//! number of routes and outcomes is fixed, so the map is too.

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};

use crate::handler::{HttpAnswer, HttpBinding};
use crate::idempotency::REPLAYED_HEADER;

/// `(route, outcome)` to how many requests ended so since the process started.
static COUNTS: Mutex<BTreeMap<(String, &'static str), u64>> = Mutex::new(BTreeMap::new());

/// Counts one request of `binding`'s route that a guard answered with `outcome`.
pub(crate) fn count(binding: &HttpBinding, outcome: &'static str) {
    let route = format!("{} {}", binding.method.as_str(), binding.path);
    let mut counts = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    *counts.entry((route, outcome)).or_default() += 1;
}

/// Counts the answer of a request with an `Idempotency-Key`, unless a new run gave it.
pub(crate) fn count_keyed(binding: &HttpBinding, ans: &HttpAnswer) {
    if ans.headers.iter().any(|(name, _)| name == REPLAYED_HEADER) {
        return count(binding, "replayed");
    }
    let outcome = match ans.body.get("error").and_then(serde_json::Value::as_str) {
        Some("idempotency_key_in_use") => "key_in_use",
        Some("idempotency_key_reused") => "key_reused",
        Some("idempotency_key_required") => "key_missing",
        _ => return,
    };
    count(binding, outcome);
}

/// Every route and outcome counted so far.
pub fn guard_counts() -> Vec<(String, &'static str, u64)> {
    let counts = COUNTS.lock().unwrap_or_else(PoisonError::into_inner);
    counts
        .iter()
        .map(|((route, outcome), n)| (route.clone(), *outcome, *n))
        .collect()
}
