//! The AI account of somebody who uses the Studio of a published app. The server keeps none: it
//! seals the account and the person's browser holds it, in a cookie no script reads. Neither half
//! is of use alone, and the sealed text opens for that person only, in this service (BLOK-697).

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use blok_domain::BlokError;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::hmac;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};

use super::account::Kept;
use super::{NODE, refused};

/// Set apart from whatever else the secret is for.
const PURPOSE: &[u8] = b"blok studio: the ai account of a person, v1";
/// After this the key is asked for again.
const LASTS_SECONDS: u64 = 30 * 24 * 60 * 60;
/// Browsers drop a cookie past 4,096 bytes with its name and attributes.
const MOST: usize = 3_600;

pub(super) struct Seal(LessSafeKey);

#[derive(Serialize, Deserialize)]
struct Sealed {
    account: Kept,
    /// The cookie's own end is the browser's word.
    until: u64,
}

fn failed(what: &str) -> BlokError {
    BlokError::unexpected(format!("{what} the AI account failed."), NODE)
}

impl Seal {
    /// Under a key made from `secret`, or, without one, a key that ends with this process.
    pub(super) fn new(secret: Option<&[u8]>) -> Result<Self, BlokError> {
        let mut random = [0_u8; 32];
        let secret = if let Some(secret) = secret {
            secret
        } else {
            let filled = SystemRandom::new().fill(&mut random);
            filled.map_err(|_| failed("Making a key for"))?;
            &random
        };
        let key = hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, secret), PURPOSE);
        let key = UnboundKey::new(&AES_256_GCM, key.as_ref());
        let key = key.map_err(|_| failed("Making a key for"))?;
        Ok(Self(LessSafeKey::new(key)))
    }

    /// The account for the browser of `person`, and for how many seconds.
    pub(super) fn close(
        &self,
        account: &Kept,
        person: &str,
        now: u64,
    ) -> Result<(String, u64), BlokError> {
        let whole = Sealed {
            account: account.clone(),
            until: now + LASTS_SECONDS,
        };
        let mut data = serde_json::to_vec(&whole).map_err(|_| failed("Sealing"))?;
        let mut nonce = [0_u8; NONCE_LEN];
        let filled = SystemRandom::new().fill(&mut nonce);
        filled.map_err(|_| failed("Sealing"))?;
        let (of, person) = (
            Nonce::assume_unique_for_key(nonce),
            Aad::from(person.as_bytes()),
        );
        let sealed = self.0.seal_in_place_append_tag(of, person, &mut data);
        sealed.map_err(|_| failed("Sealing"))?;
        let text = B64.encode([&nonce[..], &data].concat());
        if text.len() > MOST {
            let why = "The key, the model and the address are too long to keep in a browser.";
            return Err(refused("invalid_ai_account", why));
        }
        Ok((text, LASTS_SECONDS))
    }

    /// `None` for a text of somebody else, of another service, that ended, or that is none.
    pub(super) fn open(&self, sealed: &str, person: &str, now: u64) -> Option<Kept> {
        let mut data = B64.decode(sealed).ok()?;
        let (nonce, data) = data.split_at_mut_checked(NONCE_LEN)?;
        let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
        let person = Aad::from(person.as_bytes());
        let plain = self.0.open_in_place(nonce, person, data).ok()?;
        let whole: Sealed = serde_json::from_slice(plain).ok()?;
        (now < whole.until).then_some(whole.account)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::super::account::Provider;
    use super::*;

    fn account(key: &str) -> Kept {
        Kept {
            provider: Provider::Anthropic,
            api_key: key.to_owned(),
            model: "m".to_owned(),
            api_base: None,
        }
    }

    #[test]
    fn it_opens_for_who_it_is_of_and_until_it_ends() {
        let seal = Seal::new(Some(b"secret")).unwrap();
        let (text, seconds) = seal.close(&account("sk-ana"), "panel:ana", 100).unwrap();
        assert!(
            text.chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_".contains(c))
        );
        let opened = |seal: &Seal, who, now| seal.open(&text, who, now).map(|one| one.api_key);
        let ana = Some("sk-ana".to_owned());
        assert_eq!(opened(&seal, "panel:ana", 100 + seconds - 1), ana);
        assert_eq!(opened(&seal, "panel:ana", 100 + seconds), None);
        assert_eq!(opened(&seal, "panel:bia", 100), None);
        let again = Seal::new(Some(b"secret")).unwrap();
        assert_eq!(opened(&again, "panel:ana", 100), ana);
        for other in [Some(&b"another"[..]), None] {
            assert_eq!(opened(&Seal::new(other).unwrap(), "panel:ana", 100), None);
        }
        for broken in ["", "x", "AAAA", &text[1..]] {
            assert!(seal.open(broken, "panel:ana", 100).is_none());
        }
    }

    #[test]
    fn what_no_browser_keeps_is_refused() {
        let seal = Seal::new(None).unwrap();
        let long = seal.close(&account(&"k".repeat(4_000)), "panel:ana", 0);
        assert_eq!(long.unwrap_err().code, "invalid_ai_account");
    }
}
