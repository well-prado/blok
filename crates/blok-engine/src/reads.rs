//! What a step with `neverStore` read, known again without being stored (ADR 0083).
//!
//! Such a step runs again each time its run goes on. The run keeps a keyed digest of what it
//! returned, before anything the run does by it. When it returns the same, all that follows goes as
//! it would have gone. When it does not, what it returned the first time is lost: whatever ended
//! before stands, and what would still use it fails.
//!
//! The key is random, one for each run, joined with a secret of the installation when it has one.
//! Both the key and the digests are erased when the run ends.

use std::fmt::Write as _;

use blok_domain::BlokError;
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::Value;

/// The run's own key, beside its steps: no step name holds a `~`.
pub(crate) const RUN_KEY: &str = "~key";
/// Appended to a step's key for the digest of what it read.
const READ: &str = "~read";

/// The key of the digest of what the step `step_key` read.
pub(crate) fn read_key(step_key: &str) -> String {
    format!("{step_key}{READ}")
}

/// Whether the journal's row `key` is a digest or the key of the digests: gone when the run ends.
pub(crate) fn ends_with_run(key: &str) -> bool {
    key == RUN_KEY || key.ends_with(READ)
}

/// A new key for the digests of one run.
pub(crate) fn new_key() -> Result<String, BlokError> {
    let mut bytes = [0_u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| BlokError::unexpected("No random bytes for the run's key.", "engine"))?;
    Ok(hex(&bytes))
}

/// The digest of `value` under the run's key and the installation's secret.
pub(crate) fn digest(value: &Value, run_key: &str, secret: &str) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, format!("{run_key}.{secret}").as_bytes());
    hex(hmac::sign(&key, value.to_string().as_bytes()).as_ref())
}

fn hex(bytes: &[u8]) -> String {
    let text = String::with_capacity(bytes.len() * 2);
    bytes.iter().fold(text, |mut text, byte| {
        let _ = write!(text, "{byte:02x}");
        text
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_digest_needs_both_the_key_and_the_secret() -> Result<(), BlokError> {
        let (one, other) = (new_key()?, new_key()?);
        let item = json!({ "id": "a" });
        assert_eq!(digest(&item, &one, "s"), digest(&item, &one, "s"));
        assert_ne!(digest(&item, &one, "s"), digest(&item, &other, "s"));
        assert_ne!(digest(&item, &one, "s"), digest(&item, &one, "t"));
        assert_ne!(
            digest(&item, &one, "s"),
            digest(&json!({ "id": "b" }), &one, "s")
        );
        assert!(ends_with_run(RUN_KEY) && ends_with_run(&read_key("in:step[2]")));
        assert!(!ends_with_run("step~if") && !ends_with_run("read"));
        Ok(())
    }
}
