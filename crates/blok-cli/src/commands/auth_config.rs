//! The `Authenticator` of `blokctl serve`, built from `--jwt-secret` and the `BLOK_JWT_*`
//! environment (ADR 0030).
//!
//! | Variable | Meaning |
//! |---|---|
//! | `BLOK_JWT_SECRET` (`--jwt-secret`) | HS256 secret tokens are signed and verified with |
//! | `BLOK_JWT_PREVIOUS_SECRETS` | retired secrets, comma-separated: verify only, so rotating logs no one out |
//! | `BLOK_JWT_JWKS_URL` | HTTPS JWKS of an external provider: RS256 and ES256 tokens |
//! | `BLOK_JWT_ISSUER`, `BLOK_JWT_AUDIENCE` | required `iss` and `aud` of every token |
//! | `BLOK_JWT_MAX_AGE_SECONDS` | oldest `iat` accepted (tokens must then carry `iat`) |
//! | `BLOK_JWT_LEEWAY_SECONDS` | clock skew tolerated on `exp`, `nbf`, `iat`: 30 by default, 300 at most |

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::SystemClock;
use blok_http::Authenticator;
use blok_http::jwt::{JWKS_MAX_BYTES, JwksCache, JwksFetcher, JwtAuthenticator, JwtPolicy};

const DEFAULT_LEEWAY_SECS: u64 = 30;
const MAX_LEEWAY_SECS: u64 = 300;
/// A token without `kid` is tried against every secret: keep that a handful.
const MAX_PREVIOUS_SECRETS: usize = 8;
/// A shorter HS256 secret can be guessed offline from a single token.
const MIN_SECRET_BYTES: usize = 32;
const JWKS_TIMEOUT: Duration = Duration::from_secs(5);

/// Reads one environment variable (`std::env::var(..).ok()` outside tests).
pub type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

/// The production authenticator for `secret` (the `--jwt-secret` flag or `BLOK_JWT_SECRET`) and
/// the `BLOK_JWT_*` environment. `None` when neither a secret nor a JWKS URL is set: routes that
/// require auth then refuse to boot.
pub fn production_authenticator(
    secret: Option<&str>,
    env: Env<'_>,
) -> Result<Option<Arc<dyn Authenticator>>, BlokError> {
    let secret = secret.filter(|s| !s.is_empty());
    let previous = previous_secrets(env)?;
    let jwks_url = non_empty(env("BLOK_JWT_JWKS_URL"));
    if secret.is_none() && !previous.is_empty() {
        return Err(config_error(
            "BLOK_JWT_PREVIOUS_SECRETS needs BLOK_JWT_SECRET: the current secret signs, the previous ones only verify.",
        ));
    }
    if secret.is_none() && jwks_url.is_none() {
        return Ok(None);
    }
    if let Some(short) = secret.filter(|s| s.len() < MIN_SECRET_BYTES) {
        eprintln!(
            "[blok] warning: BLOK_JWT_SECRET is {} bytes; use at least {MIN_SECRET_BYTES} random bytes (openssl rand -base64 48).",
            short.len()
        );
    }
    let mut auth = JwtAuthenticator::new(secret.unwrap_or_default().as_bytes().to_vec())
        .with_previous_secrets(previous.into_iter().map(String::into_bytes))
        .with_policy(policy(env)?);
    if let Some(url) = jwks_url {
        auth = auth.with_jwks(Arc::new(jwks_cache(&url)?));
    }
    Ok(Some(Arc::new(auth)))
}

/// The fields of the `jwt` connection `blokctl serve` binds for `@blok/auth`: the secret it signs
/// with, and the `iss` and `aud` its tokens must carry to pass [`production_authenticator`].
pub fn jwt_connection(secret: &str, env: Env<'_>) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::from([("secret".to_owned(), secret.to_owned())]);
    for (field, var) in [
        ("issuer", "BLOK_JWT_ISSUER"),
        ("audience", "BLOK_JWT_AUDIENCE"),
    ] {
        if let Some(value) = non_empty(env(var)) {
            fields.insert(field.to_owned(), value);
        }
    }
    fields
}

fn previous_secrets(env: Env<'_>) -> Result<Vec<String>, BlokError> {
    let raw = env("BLOK_JWT_PREVIOUS_SECRETS").unwrap_or_default();
    let secrets: Vec<String> = raw
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if secrets.len() > MAX_PREVIOUS_SECRETS {
        return Err(config_error(format!(
            "BLOK_JWT_PREVIOUS_SECRETS lists {} secrets; keep at most {MAX_PREVIOUS_SECRETS} and drop each once the tokens it signed have expired.",
            secrets.len()
        )));
    }
    Ok(secrets)
}

fn policy(env: Env<'_>) -> Result<JwtPolicy, BlokError> {
    let leeway_secs = seconds(env, "BLOK_JWT_LEEWAY_SECONDS")?.unwrap_or(DEFAULT_LEEWAY_SECS);
    if leeway_secs > MAX_LEEWAY_SECS {
        return Err(config_error(format!(
            "BLOK_JWT_LEEWAY_SECONDS is {leeway_secs}; at most {MAX_LEEWAY_SECS} (a leeway lengthens every token's life)."
        )));
    }
    let max_age_secs = seconds(env, "BLOK_JWT_MAX_AGE_SECONDS")?;
    if max_age_secs == Some(0) {
        return Err(config_error(
            "BLOK_JWT_MAX_AGE_SECONDS is 0, which refuses every token.",
        ));
    }
    Ok(JwtPolicy {
        leeway_secs,
        issuer: non_empty(env("BLOK_JWT_ISSUER")),
        audience: non_empty(env("BLOK_JWT_AUDIENCE")),
        max_age_secs,
    })
}

fn seconds(env: Env<'_>, name: &str) -> Result<Option<u64>, BlokError> {
    non_empty(env(name))
        .map(|raw| {
            raw.parse::<u64>().map_err(|_| {
                config_error(format!(
                    "{name} must be a whole number of seconds, not {raw:?}."
                ))
            })
        })
        .transpose()
}

/// Keys fetched in the clear could be swapped on the way: HTTPS, or plain HTTP on loopback.
fn jwks_cache(url: &str) -> Result<JwksCache, BlokError> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|e| config_error(format!("BLOK_JWT_JWKS_URL is not a URL: {e}.")))?;
    let loopback = matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if parsed.scheme() != "https" && !(parsed.scheme() == "http" && loopback) {
        return Err(config_error(
            "BLOK_JWT_JWKS_URL must be https:// (plain http only on localhost).",
        ));
    }
    let client = blok_server::with_extra_roots(reqwest::Client::builder())
        .timeout(JWKS_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| config_error(format!("JWKS client: {e}")))?;
    Ok(JwksCache::new(
        url,
        Arc::new(HttpJwks { client }),
        Arc::new(SystemClock),
    ))
}

#[derive(Debug)]
struct HttpJwks {
    client: reqwest::Client,
}

#[async_trait]
impl JwksFetcher for HttpJwks {
    async fn fetch(&self, url: &str) -> Result<Vec<u8>, String> {
        let mut res = self
            .client
            .get(url)
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !res.status().is_success() {
            return Err(format!("HTTP {}", res.status()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|e| e.to_string())? {
            body.extend_from_slice(&chunk);
            if body.len() > JWKS_MAX_BYTES {
                return Err(format!("the document is over {JWKS_MAX_BYTES} bytes"));
            }
        }
        Ok(body)
    }

    fn failed(&self, url: &str, reason: &str) {
        eprintln!("[blok] JWKS fetch from {url} failed: {reason}; keeping the keys held.");
    }
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

fn config_error(message: impl Into<String>) -> BlokError {
    BlokError::new(
        "invalid_auth_config",
        message,
        "cli.auth",
        ErrorCategory::Configuration,
    )
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use blok_engine::Clock as _;

    use super::*;

    fn env_of(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let vars: BTreeMap<String, String> = vars
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| vars.get(name).cloned()
    }

    #[test]
    fn nothing_configured_builds_no_authenticator() {
        assert!(
            production_authenticator(None, &env_of(&[]))
                .unwrap()
                .is_none()
        );
        assert!(
            production_authenticator(Some(""), &env_of(&[]))
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test]
    async fn the_environment_sets_rotation_and_the_policy() {
        let env = env_of(&[
            ("BLOK_JWT_PREVIOUS_SECRETS", " old-1 , ,old-2"),
            ("BLOK_JWT_ISSUER", "https://pay.example"),
            ("BLOK_JWT_AUDIENCE", "payments"),
            ("BLOK_JWT_MAX_AGE_SECONDS", "86400"),
        ]);
        assert_eq!(previous_secrets(&env).unwrap(), ["old-1", "old-2"]);
        let policy = policy(&env).unwrap();
        assert_eq!(policy.leeway_secs, DEFAULT_LEEWAY_SECS);
        assert_eq!(policy.max_age_secs, Some(86_400));

        let auth = production_authenticator(Some("cur-cur-cur-cur"), &env)
            .unwrap()
            .unwrap();
        let bearer = |secret: &[u8], iss: &str| {
            let now = blok_engine::SystemClock.now_ms() / 1_000;
            let claims =
                serde_json::json!({ "sub": "usr_1", "iss": iss, "aud": "payments", "iat": now });
            let token = blok_http::sign_jwt_hs256(secret, &claims);
            blok_http::HttpRequest {
                headers: BTreeMap::from([(
                    "authorization".to_owned(),
                    blok_http::HeaderValue::Single(format!("Bearer {token}")),
                )]),
                ..blok_http::HttpRequest::default()
            }
        };
        let pay = "https://pay.example";
        assert!(auth.authenticate(&bearer(b"old-2", pay)).await.is_some());
        assert!(
            auth.authenticate(&bearer(b"cur-cur-cur-cur", pay))
                .await
                .is_some()
        );
        assert!(auth.authenticate(&bearer(b"other", pay)).await.is_none());
        assert!(
            auth.authenticate(&bearer(b"cur-cur-cur-cur", "https://evil.example"))
                .await
                .is_none()
        );
        let fields = jwt_connection("cur-cur-cur-cur", &env);
        assert_eq!(fields["issuer"], "https://pay.example");
        assert_eq!(fields["audience"], "payments");
    }

    #[test]
    fn bad_settings_refuse_to_boot() {
        let refused = |secret: Option<&str>, vars: &[(&str, &str)]| {
            production_authenticator(secret, &env_of(vars)).is_err()
        };
        assert!(refused(None, &[("BLOK_JWT_PREVIOUS_SECRETS", "old")]));
        assert!(refused(
            Some("s"),
            &[("BLOK_JWT_PREVIOUS_SECRETS", "1,2,3,4,5,6,7,8,9")]
        ));
        assert!(refused(Some("s"), &[("BLOK_JWT_LEEWAY_SECONDS", "301")]));
        assert!(refused(Some("s"), &[("BLOK_JWT_LEEWAY_SECONDS", "30s")]));
        assert!(refused(Some("s"), &[("BLOK_JWT_MAX_AGE_SECONDS", "0")]));
        for url in [
            "http://id.example/jwks",
            "ftp://id.example/jwks",
            "not a url",
        ] {
            assert!(refused(None, &[("BLOK_JWT_JWKS_URL", url)]), "{url}");
        }
        for url in ["https://id.example/jwks", "http://127.0.0.1:3150/jwks"] {
            let auth = production_authenticator(None, &env_of(&[("BLOK_JWT_JWKS_URL", url)]));
            assert!(auth.unwrap().is_some(), "{url}");
        }
    }
}
