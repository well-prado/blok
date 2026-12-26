//! The keyring of the `db` connection store (ADR 0055 §1): a root key from `BLOK_SECRETS_KEY`
//! (base64, or `file:<path>`), decrypt-only ones from `BLOK_SECRETS_PREVIOUS_KEYS`, and the keys
//! derived from them with HKDF-SHA256, never stored.
//!
//! A value is sealed as `v2:<kid>:<epoch>:<iv>:<ciphertext+tag>` with AES-256-GCM under
//! `HKDF(root, salt = kid, info = "blok-secrets/v2/app-store/-/<epoch>")`, and associated data
//! `blok_secret_versions/<name>/<version>`: a ciphertext copied into another row or version
//! fails to open. The hash chains of the read log and the audit are HMAC-SHA256 under the purpose
//! key `audit-chain`, so a row written by anyone without the key breaks the chain.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as B64;
use blok_domain::{BlokError, ErrorCategory};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use ring::{hkdf, hmac};
use sha2::{Digest, Sha256};

/// Where the root key comes from.
pub(crate) const KEY_ENV: &str = "BLOK_SECRETS_KEY";
/// Comma-separated root keys that still open values but no longer seal (a root key rotation).
pub(crate) const PREVIOUS_KEYS_ENV: &str = "BLOK_SECRETS_PREVIOUS_KEYS";
/// The epoch new values are sealed under.
const EPOCH: u32 = 1;

fn conf(message: String) -> BlokError {
    BlokError::new(
        "secrets_key",
        message,
        "cli.secrets",
        ErrorCategory::Configuration,
    )
}

/// A root key and its id: `k` and the first 8 hex digits of the key's SHA-256.
#[derive(Clone)]
struct RootKey {
    kid: String,
    key: [u8; 32],
}

impl RootKey {
    fn new(key: [u8; 32]) -> Self {
        let digest = Sha256::digest(key);
        let kid = digest.iter().take(4).fold(String::from("k"), |mut id, b| {
            use std::fmt::Write as _;
            let _ = write!(id, "{b:02x}");
            id
        });
        Self { kid, key }
    }

    fn prk(&self) -> hkdf::Prk {
        hkdf::Salt::new(hkdf::HKDF_SHA256, self.kid.as_bytes()).extract(&self.key)
    }
}

fn info(purpose: &str, epoch: u32) -> String {
    format!("blok-secrets/v2/{purpose}/-/{epoch}")
}

/// The active root key that seals, and the ones that only open.
#[derive(Clone)]
pub(crate) struct Keyring {
    active: RootKey,
    previous: Vec<RootKey>,
}

impl std::fmt::Debug for Keyring {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keyring")
            .field("kid", &self.active.kid)
            .finish_non_exhaustive()
    }
}

impl Keyring {
    /// The keyring `env` names: `BLOK_SECRETS_KEY` is required.
    pub(crate) fn from_env(env: &dyn Fn(&str) -> Option<String>) -> Result<Self, BlokError> {
        let text = env(KEY_ENV).filter(|t| !t.trim().is_empty()).ok_or_else(|| {
            conf(format!(
                "The db connection store needs {KEY_ENV}: 32 random bytes in base64 (openssl rand -base64 32), or file:<path>."
            ))
        })?;
        let active = RootKey::new(crate::sealed::decode_key(&text, KEY_ENV)?);
        let mut previous = Vec::new();
        for part in env(PREVIOUS_KEYS_ENV).unwrap_or_default().split(',') {
            if !part.trim().is_empty() {
                previous.push(RootKey::new(crate::sealed::decode_key(
                    part,
                    PREVIOUS_KEYS_ENV,
                )?));
            }
        }
        Ok(Self { active, previous })
    }

    /// The keyring of the database at hand: `BLOK_SECRETS_KEY`; for this folder's own dev database
    /// (`dev`), without the variable, the key file `connection seal` uses (`~/.blok/keys/`), made
    /// on the first use. Any other database must be told its key: one made here would seal values
    /// the app that serves it cannot open.
    pub(crate) fn for_project(project_dir: &std::path::Path, dev: bool) -> Result<Self, BlokError> {
        let env = |name: &str| std::env::var(name).ok();
        let given = env(KEY_ENV).is_some_and(|t| !t.trim().is_empty());
        if given || !dev {
            return Self::from_env(&env);
        }
        let home = crate::project::home_dir();
        crate::sealed::create_key(project_dir, home.as_deref()).map(Self::single)
    }

    /// A keyring of one key.
    pub(crate) fn single(key: [u8; 32]) -> Self {
        Self {
            active: RootKey::new(key),
            previous: Vec::new(),
        }
    }

    /// The active key's id.
    pub(crate) fn kid(&self) -> &str {
        &self.active.kid
    }

    /// Whether `sealed` was sealed under the active key.
    pub(crate) fn is_current(&self, sealed: &str) -> bool {
        sealed.split(':').nth(1) == Some(self.kid())
    }

    fn by_kid(&self, kid: &str) -> Option<&RootKey> {
        std::iter::once(&self.active)
            .chain(&self.previous)
            .find(|k| k.kid == kid)
    }

    /// Seals `plain` for version `version` of connection `name`.
    pub(crate) fn seal(&self, plain: &str, name: &str, version: i64) -> Result<String, BlokError> {
        self.seal_as(plain, &aad(name, version))
    }

    /// Seals `plain` for the place `aad` names.
    pub(crate) fn seal_as(&self, plain: &str, aad: &str) -> Result<String, BlokError> {
        let cipher = aead_key(&self.active, EPOCH)?;
        let mut iv = [0u8; NONCE_LEN];
        SystemRandom::new()
            .fill(&mut iv)
            .map_err(|_| conf("No randomness for a nonce.".into()))?;
        let mut data = plain.as_bytes().to_vec();
        cipher
            .seal_in_place_append_tag(
                Nonce::assume_unique_for_key(iv),
                Aad::from(aad.as_bytes()),
                &mut data,
            )
            .map_err(|_| conf("Sealing failed.".into()))?;
        Ok(format!(
            "v2:{}:{EPOCH}:{}:{}",
            self.active.kid,
            B64.encode(iv),
            B64.encode(data)
        ))
    }

    /// Opens a value sealed for version `version` of `name`; `None` when it does not open there
    /// (another key, another row, or changed).
    pub(crate) fn open(&self, sealed: &str, name: &str, version: i64) -> Option<String> {
        self.open_as(sealed, &aad(name, version))
    }

    /// Opens a value sealed with [`Self::seal_as`] for the same place.
    pub(crate) fn open_as(&self, sealed: &str, aad: &str) -> Option<String> {
        let mut parts = sealed.split(':');
        let (Some("v2"), Some(kid), Some(epoch), Some(iv), Some(body), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return None;
        };
        let root = self.by_kid(kid)?;
        let cipher = aead_key(root, epoch.parse().ok()?).ok()?;
        let iv = <[u8; NONCE_LEN]>::try_from(B64.decode(iv).ok()?.as_slice()).ok()?;
        let mut data = B64.decode(body).ok()?;
        let plain = cipher
            .open_in_place(
                Nonce::assume_unique_for_key(iv),
                Aad::from(aad.as_bytes()),
                &mut data,
            )
            .ok()?;
        String::from_utf8(plain.to_vec()).ok()
    }

    /// The chain hash of a log row: HMAC-SHA256 over the previous hash and the row's fields.
    pub(crate) fn chain_hash(
        &self,
        prev_hash: &str,
        fields: &serde_json::Value,
    ) -> Result<String, BlokError> {
        Self::chain_hash_with(&self.active, prev_hash, fields)
    }

    /// Whether `hash` is the chain hash of that row under the active key or a previous one: a row
    /// written before the root key changed still checks while `BLOK_SECRETS_PREVIOUS_KEYS` names it.
    pub(crate) fn chain_matches(
        &self,
        hash: &str,
        prev_hash: &str,
        fields: &serde_json::Value,
    ) -> Result<bool, BlokError> {
        for key in std::iter::once(&self.active).chain(&self.previous) {
            if Self::chain_hash_with(key, prev_hash, fields)? == hash {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn chain_hash_with(
        root: &RootKey,
        prev_hash: &str,
        fields: &serde_json::Value,
    ) -> Result<String, BlokError> {
        let info = info("audit-chain", 1);
        let parts = [info.as_bytes()];
        let prk = root.prk();
        let key: hmac::Key = prk
            .expand(&parts, hmac::HMAC_SHA256)
            .map(hmac::Key::from)
            .map_err(|_| conf("Deriving the audit key failed.".into()))?;
        let message = format!("{prev_hash}\n{fields}");
        Ok(hex(hmac::sign(&key, message.as_bytes()).as_ref()))
    }
}

fn aead_key(root: &RootKey, epoch: u32) -> Result<LessSafeKey, BlokError> {
    let info = info("app-store", epoch);
    let parts = [info.as_bytes()];
    let prk = root.prk();
    let okm = prk
        .expand(&parts, &AES_256_GCM)
        .map_err(|_| conf("Deriving the data key failed.".into()))?;
    Ok(LessSafeKey::new(UnboundKey::from(okm)))
}

/// The associated data binding a ciphertext to its row and version.
pub(crate) fn aad(name: &str, version: i64) -> String {
    format!("blok_secret_versions/{name}/{version}")
}

/// SHA-256 of `text` in lower-case hex.
pub(crate) fn sha256_hex(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::with_capacity(64), |mut out, b| {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
        out
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_value_opens_only_for_its_own_name_and_version() {
        let ring = Keyring::single([7; 32]);
        let sealed = ring.seal("{\"apiKey\":\"sk\"}", "stripe", 2).unwrap();
        assert!(sealed.starts_with(&format!("v2:{}:1:", ring.kid())));
        assert_eq!(
            ring.open(&sealed, "stripe", 2).unwrap(),
            "{\"apiKey\":\"sk\"}"
        );
        assert!(ring.open(&sealed, "stripe", 3).is_none(), "another version");
        assert!(ring.open(&sealed, "resend", 2).is_none(), "another row");
        assert!(
            Keyring::single([8; 32])
                .open(&sealed, "stripe", 2)
                .is_none()
        );
    }

    #[test]
    fn a_previous_key_still_opens_what_it_sealed() {
        let old = Keyring::single([1; 32]);
        let sealed = old.seal("x", "n", 1).unwrap();
        let k1 = B64.encode([1u8; 32]);
        let k2 = B64.encode([2u8; 32]);
        let env = move |name: &str| match name {
            KEY_ENV => Some(k2.clone()),
            PREVIOUS_KEYS_ENV => Some(k1.clone()),
            _ => None,
        };
        let ring = Keyring::from_env(&env).unwrap();
        assert_eq!(ring.open(&sealed, "n", 1).as_deref(), Some("x"));
        assert!(ring.seal("y", "n", 2).unwrap().contains(ring.kid()));
    }
}
