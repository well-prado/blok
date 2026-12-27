//! The run journal at rest (CORE-11): run inputs, outputs, callers, step outputs, undos and signal
//! payloads sealed with AES-256-GCM under a key the database never sees, so a dump or a replica
//! of it holds no customer data in clear. Off without a key.
//!
//! A sealed column reads `sealed:v1:<key id>:<base64 of nonce, ciphertext and tag>`, which is not
//! JSON, so no value a caller sends can pass for one. A row written before the key was set is
//! still read. Each value is bound to its run and its place there: one copied to another row does
//! not open.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::SEALED_VALUE;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use serde_json::json;
use sqlx::Row;

use crate::store::{SqlStore, map_sql_err};

const PREFIX: &str = "sealed:v1:";
/// Hex characters of a key's id, the start of its SHA-256.
const KEY_ID: usize = 8;

/// Whether an opened text is [`SEALED_VALUE`].
pub(crate) fn is_closed(text: &str) -> bool {
    text.trim_matches('"') == SEALED_VALUE
}

/// The keys of a sealed journal: the first seals, every one opens.
pub struct JournalSeal {
    /// `None` only for a process that shows runs and was given no key.
    current: Option<(String, LessSafeKey)>,
    previous: Vec<(String, LessSafeKey)>,
    random: SystemRandom,
    /// A value no key opens reads as [`SEALED_VALUE`] instead of failing.
    to_look: bool,
}

impl fmt::Debug for JournalSeal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JournalSeal")
            .field("key", &self.current.as_ref().map(|(id, _)| id))
            .finish_non_exhaustive()
    }
}

fn refused(message: String) -> BlokError {
    BlokError::new(
        "journal_sealed",
        message,
        "store.sql",
        ErrorCategory::Configuration,
    )
    .with_retryable(false)
}

fn key(text: &str) -> Result<(String, LessSafeKey), BlokError> {
    let refuse = || refused("A journal key must be 32 bytes in base64.".to_owned());
    let bytes = B64.decode(text.trim()).map_err(|_| refuse())?;
    let sealing = UnboundKey::new(&AES_256_GCM, &bytes).map_err(|_| refuse())?;
    let mut id = String::with_capacity(KEY_ID);
    for byte in digest(&SHA256, &bytes).as_ref().iter().take(KEY_ID / 2) {
        use fmt::Write as _;
        let _ = write!(id, "{byte:02x}");
    }
    Ok((id, LessSafeKey::new(sealing)))
}

impl JournalSeal {
    /// `current` seals; `previous` keys still open what they sealed. Each is 32 bytes in base64.
    pub fn new<'a>(
        current: &str,
        previous: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, BlokError> {
        Ok(Self {
            current: Some(key(current)?),
            previous: previous.into_iter().map(key).collect::<Result<_, _>>()?,
            random: SystemRandom::new(),
            to_look: false,
        })
    }

    /// For a process that shows runs and holds none.
    fn to_look(given: Option<Self>) -> Self {
        let none = Self {
            current: None,
            previous: Vec::new(),
            random: SystemRandom::new(),
            to_look: true,
        };
        Self {
            to_look: true,
            ..given.unwrap_or(none)
        }
    }

    fn seal(&self, place: &Place<'_>, plain: String) -> Result<String, BlokError> {
        let Some((id, key)) = &self.current else {
            return Ok(plain);
        };
        let failed = || refused("A run could not be sealed.".to_owned());
        let mut nonce = [0_u8; NONCE_LEN];
        self.random.fill(&mut nonce).map_err(|_| failed())?;
        let mut data = plain.into_bytes();
        let tag = key
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(place.bound()),
                &mut data,
            )
            .map_err(|_| failed())?;
        let whole = [&nonce, data.as_slice(), tag.as_ref()].concat();
        Ok(format!("{PREFIX}{id}:{}", B64.encode(whole)))
    }

    fn find(&self, id: &str) -> Option<&LessSafeKey> {
        self.current
            .iter()
            .chain(&self.previous)
            .find(|(known, _)| known == id)
            .map(|(_, key)| key)
    }

    fn open(&self, place: &Place<'_>, id: &str, sealed: &str) -> Option<String> {
        let mut whole = B64.decode(sealed).ok()?;
        let (nonce, data) = whole.split_at_mut_checked(NONCE_LEN)?;
        let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
        let bound = Aad::from(place.bound());
        let plain = self.find(id)?.open_in_place(nonce, bound, data).ok()?;
        String::from_utf8(plain.to_vec()).ok()
    }
}

/// SQL that is true of the runs (`run`, a row of `blok_runs`) this process can read whole. While an
/// app gains or changes its key the old and the new process share one journal for a moment: a run
/// the other one sealed is left to it, or the claim would spend an attempt on a run it cannot open
/// and take the rest of its batch down with it (BLOK-331).
pub(crate) fn readable_runs(seal: Option<&JournalSeal>, run: &str) -> String {
    let ids = seal.map_or_else(String::new, |seal| {
        seal.current
            .iter()
            .chain(&seal.previous)
            .map(|(id, _)| format!("'{id}'"))
            .collect::<Vec<_>>()
            .join(", ")
    });
    let foreign = |column: &str| {
        let sealed = format!("SUBSTR({column}, 1, {}) = '{PREFIX}'", PREFIX.len());
        if ids.is_empty() {
            return sealed;
        }
        let start = PREFIX.len() + 1;
        format!("({sealed} AND SUBSTR({column}, {start}, {KEY_ID}) NOT IN ({ids}))")
    };
    let input = foreign(&format!("{run}.input_json"));
    let (step, signal) = (foreign("s.output_json"), foreign("s.payload_json"));
    format!(
        "NOT {input}
         AND NOT EXISTS (SELECT 1 FROM blok_run_steps s WHERE s.run_id = {run}.run_id AND {step})
         AND NOT EXISTS (SELECT 1 FROM blok_run_signals s WHERE s.run_id = {run}.run_id AND {signal})"
    )
}

/// Where a value lives: the run, the column, and the step or signal it belongs to.
#[derive(Clone, Copy)]
pub(crate) struct Place<'a> {
    pub run_id: &'a str,
    pub column: &'static str,
    pub key: &'a str,
}

impl<'a> Place<'a> {
    pub const fn of_run(run_id: &'a str, column: &'static str) -> Self {
        Self {
            run_id,
            column,
            key: "",
        }
    }

    pub const fn of_step(run_id: &'a str, step_key: &'a str) -> Self {
        Self {
            run_id,
            column: "step",
            key: step_key,
        }
    }

    /// Lengths first, so no two places read alike.
    fn bound(&self) -> Vec<u8> {
        format!(
            "{}:{}:{}:{}{}",
            self.column,
            self.run_id.len(),
            self.key.len(),
            self.run_id,
            self.key
        )
        .into_bytes()
    }
}

/// `plain` as the column stores it.
pub(crate) fn sealed(
    seal: Option<&JournalSeal>,
    place: &Place<'_>,
    plain: String,
) -> Result<String, BlokError> {
    match seal {
        Some(seal) => seal.seal(place, plain),
        None => Ok(plain),
    }
}

/// The JSON text of a column, sealed or not.
pub(crate) fn opened(
    seal: Option<&JournalSeal>,
    place: &Place<'_>,
    stored: String,
) -> Result<String, BlokError> {
    let Some((id, data)) = stored
        .strip_prefix(PREFIX)
        .and_then(|rest| rest.split_once(':'))
    else {
        return Ok(stored);
    };
    if let Some(seal) = seal.filter(|seal| seal.to_look) {
        let closed = || json!(SEALED_VALUE).to_string();
        return Ok(seal.open(place, id, data).unwrap_or_else(closed));
    }
    seal.and_then(|seal| seal.open(place, id, data))
        .ok_or_else(|| {
            refused(format!(
                "Run {} is sealed under journal key {id}, which does not open it: set it in BLOK_JOURNAL_KEY or BLOK_JOURNAL_PREVIOUS_KEYS.",
                place.run_id
            ))
        })
}

impl SqlStore {
    /// Opens with `seal` what it can, for a process that shows runs and holds none: one sealed
    /// under a key nobody gave it reads as [`SEALED_VALUE`], and the others as they are.
    #[must_use]
    pub fn with_seal_to_look(mut self, seal: Option<JournalSeal>) -> Self {
        self.seal = Some(std::sync::Arc::new(JournalSeal::to_look(seal)));
        self
    }

    /// Seals the run journal under `seal` from now on. Refuses, naming the missing keys, when a
    /// run that has not ended is sealed under a key this process was not given: it could not go
    /// on, and every replica would keep claiming it.
    pub async fn with_journal_seal(mut self, seal: Option<JournalSeal>) -> Result<Self, BlokError> {
        let err = |e: sqlx::Error| map_sql_err("journal_seal", &e);
        let rows = sqlx::query(
            // In two halves, each the predicate of a partial index: together Postgres would read
            // every finished run (host migration 19).
            "SELECT SUBSTR(input_json, 11, 8) AS key_id FROM blok_runs
             WHERE status IN ('running', 'waiting', 'unwinding')
               AND SUBSTR(input_json, 1, 10) = 'sealed:v1:'
             UNION
             SELECT SUBSTR(input_json, 11, 8) FROM blok_runs
             WHERE status = 'queued' AND SUBSTR(input_json, 1, 10) = 'sealed:v1:'",
        )
        .fetch_all(&mut *self.conn().await?)
        .await
        .map_err(err)?;
        let ids: Vec<String> = rows
            .iter()
            .map(|row| row.try_get("key_id").map_err(err))
            .collect::<Result<_, _>>()?;
        let known = |id: &String| seal.as_ref().is_some_and(|seal| seal.find(id).is_some());
        let missing: Vec<String> = ids.into_iter().filter(|id| !known(id)).collect();
        if !missing.is_empty() {
            return Err(refused(format!(
                "Runs that have not ended are sealed under journal key {}: set it in BLOK_JOURNAL_KEY or BLOK_JOURNAL_PREVIOUS_KEYS.",
                missing.join(", ")
            )));
        }
        self.seal = seal.map(std::sync::Arc::new);
        Ok(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
    const TWO: &str = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=";

    #[test]
    fn a_value_opens_in_its_own_place_with_its_own_key() {
        let old = JournalSeal::new(ONE, []).unwrap();
        let here = Place::of_step("run_1", "charge");
        let text = sealed(Some(&old), &here, r#"{"cpf":"1"}"#.to_owned()).unwrap();
        // With its quotes: base64 has the three letters by chance once in a few thousand runs.
        assert!(
            text.starts_with(PREFIX) && !text.contains(r#""cpf""#),
            "{text}"
        );
        assert_eq!(text.len(), text.trim().len());
        let open = |seal: Option<&JournalSeal>, place: &Place<'_>| {
            opened(seal, place, text.clone()).map_err(|e| e.code)
        };
        assert_eq!(open(Some(&old), &here).unwrap(), r#"{"cpf":"1"}"#);
        // Rotated: the new key seals, the old one still opens.
        let rotated = JournalSeal::new(TWO, [ONE]).unwrap();
        assert_eq!(open(Some(&rotated), &here).unwrap(), r#"{"cpf":"1"}"#);
        let other = JournalSeal::new(TWO, []).unwrap();
        let elsewhere = [
            Place::of_step("run_2", "charge"),
            Place::of_step("run_1", "refund"),
            Place::of_step("run_1c", "harge"),
            Place::of_run("run_1", "output"),
        ];
        let refusals = elsewhere.iter().map(|place| open(Some(&old), place));
        for refusal in refusals.chain([open(Some(&other), &here), open(None, &here)]) {
            assert_eq!(refusal, Err("journal_sealed".to_owned()));
        }
        // A row from before the key.
        let plain = opened(Some(&old), &here, "{}".to_owned()).unwrap();
        assert_eq!(plain, "{}");
    }

    #[test]
    fn a_key_is_32_bytes_of_base64() {
        for bad in ["", "short", "AAAA", "not base64!"] {
            assert!(JournalSeal::new(bad, []).is_err(), "{bad}");
        }
    }
}
