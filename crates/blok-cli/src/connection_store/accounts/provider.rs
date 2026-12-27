//! What BLOK says to an OAuth provider: the sign-in address, and the token requests (a code, a
//! refresh token, the app's own credentials, a signed assertion). No secret and no token enters
//! an error or a log.

use std::collections::BTreeMap;
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD as B64, URL_SAFE_NO_PAD as B64_URL};
use ring::rand::SystemRandom;
use ring::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::config::{AccountChoice, AccountConfig, AccountGrant, ClientAuth, TokenTrade};

const TIMEOUT: Duration = Duration::from_secs(20);
/// A token answer is a few KiB; more than this is not one.
const MAX_ANSWER: usize = 1024 * 1024;
/// What a provider says of a refresh token that no longer works, beside RFC 6749's
/// `invalid_grant`: GitHub, Slack, Microsoft.
/// Meta's 190 is a token that ended or was withdrawn.
const GONE: [&str; 10] = [
    "invalid_grant",
    "bad_refresh_token",
    "invalid_refresh_token",
    "refresh_token_expired",
    "token_expired",
    "token_revoked",
    "account_inactive",
    "interaction_required",
    "consent_required",
    "OAuthException 190",
];
/// Meta's codes for "try again later": an outage or a limit.
const META_BUSY: [&str; 4] = [" 1", " 2", " 4", " 17"];

/// The fields of a connection.
pub(crate) type Fields = BTreeMap<String, String>;

/// Why a token request gave no token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TokenError {
    /// The person must sign in again: the consent was withdrawn or the refresh token expired.
    Gone(String),
    /// The provider refuses this client or request; asking again changes nothing.
    Refused(String),
    /// The provider did not answer, or said to come back later.
    Later { why: String, wait_ms: Option<u64> },
}

/// Something the person may pick after signing in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Choice {
    pub label: String,
    pub fields: Fields,
}

/// What a token answer holds.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Grant {
    /// The connection's fields.
    pub fields: Fields,
    pub refresh_token: Option<String>,
    /// Seconds the access token lasts.
    pub expires_in: Option<i64>,
    pub refresh_expires_in: Option<i64>,
    /// The scopes given, when the answer names them.
    pub scope: Option<String>,
    /// Whose account it is, when the provider says.
    pub account: Option<String>,
}

/// `text` with each `{field}` and `{field:default}` read from `fields`. A value goes in only when
/// it is made of what a host or a path segment is: it cannot send the client to another place.
pub(crate) fn fill(text: &str, fields: &Fields) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('{') {
        let (slot, tail) = after
            .split_once('}')
            .ok_or_else(|| format!("\"{text}\" has a {{ without its }}."))?;
        let (name, default) = slot
            .split_once(':')
            .map_or((slot, None), |(name, default)| (name, Some(default)));
        let value = fields
            .get(name)
            .map(|v| v.trim())
            .filter(|v| !v.is_empty())
            .or(default)
            .ok_or_else(|| format!("the client connection needs the field \"{name}\"."))?;
        let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
        if !value.chars().all(plain) {
            return Err(format!(
                "the client connection's \"{name}\" may hold letters, digits, -, _ and . only."
            ));
        }
        out.push_str(before);
        out.push_str(value);
        rest = tail;
    }
    out.push_str(rest);
    Ok(out)
}

/// The S256 challenge of a PKCE verifier.
pub(crate) fn challenge(verifier: &str) -> String {
    B64_URL.encode(Sha256::digest(verifier.as_bytes()))
}

/// Where the person signs in.
pub(crate) fn authorize_url(
    config: &AccountConfig,
    client: &Fields,
    redirect_uri: &str,
    state: &str,
    verifier: &str,
) -> Result<String, String> {
    let base = config.authorize_url.as_deref().unwrap_or_default();
    let mut url = reqwest::Url::parse(&fill(base, client)?)
        .map_err(|e| format!("authorizeUrl is not a URL: {e}"))?;
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("response_type", "code")
            .append_pair("client_id", field(client, "clientId")?)
            .append_pair("redirect_uri", redirect_uri)
            .append_pair("state", state);
        if !config.scopes.is_empty() {
            query.append_pair("scope", &config.scope());
        }
        if config.pkce.unwrap_or(true) {
            query
                .append_pair("code_challenge", &challenge(verifier))
                .append_pair("code_challenge_method", "S256");
        }
        for (key, value) in &config.authorize_params {
            query.append_pair(key, value);
        }
    }
    Ok(url.into())
}

fn field<'a>(fields: &'a Fields, name: &str) -> Result<&'a str, String> {
    fields
        .get(name)
        .map(|v| v.trim())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("the client connection needs the field \"{name}\"."))
}

/// Talks to token endpoints.
#[derive(Debug, Clone)]
pub(crate) struct TokenClient(reqwest::Client);

impl TokenClient {
    pub(crate) fn new() -> Result<Self, String> {
        reqwest::Client::builder()
            .timeout(TIMEOUT)
            // A redirect would carry the client's secret somewhere else.
            .redirect(reqwest::redirect::Policy::none())
            .user_agent("blok")
            .build()
            .map(Self)
            .map_err(|e| format!("no HTTP client: {e}"))
    }

    /// Trades the code the provider sent back with the person for the first tokens.
    pub(crate) async fn code(
        &self,
        config: &AccountConfig,
        client: &Fields,
        code: &str,
        redirect_uri: &str,
        verifier: &str,
    ) -> Result<(Value, Grant), TokenError> {
        let mut form = vec![
            ("grant_type", "authorization_code".to_owned()),
            ("code", code.to_owned()),
            ("redirect_uri", redirect_uri.to_owned()),
        ];
        if config.pkce.unwrap_or(true) {
            form.push(("code_verifier", verifier.to_owned()));
        }
        self.ask(config, client, form).await
    }

    /// Trades a refresh token for a new access token.
    pub(crate) async fn refresh(
        &self,
        config: &AccountConfig,
        client: &Fields,
        refresh_token: &str,
    ) -> Result<(Value, Grant), TokenError> {
        let form = vec![
            ("grant_type", "refresh_token".to_owned()),
            ("refresh_token", refresh_token.to_owned()),
        ];
        self.ask(config, client, form).await
    }

    /// A token for the app itself.
    pub(crate) async fn machine(
        &self,
        config: &AccountConfig,
        client: &Fields,
        now_ms: i64,
    ) -> Result<(Value, Grant), TokenError> {
        if config.grant == AccountGrant::JwtBearer {
            let url = fill(&config.token_url, client).map_err(TokenError::Refused)?;
            let assertion =
                assertion(config, client, &url, now_ms / 1_000).map_err(TokenError::Refused)?;
            let form = vec![
                (
                    "grant_type",
                    "urn:ietf:params:oauth:grant-type:jwt-bearer".to_owned(),
                ),
                ("assertion", assertion),
            ];
            return self.ask(config, client, form).await;
        }
        let mut form = vec![("grant_type", "client_credentials".to_owned())];
        if !config.scopes.is_empty() {
            form.push(("scope", config.scope()));
        }
        self.ask(config, client, form).await
    }

    /// Trades `token` for one that lasts longer. It holds itself what renews it next, when the
    /// account has a `renew`.
    pub(crate) async fn trade(
        &self,
        config: &AccountConfig,
        client: &Fields,
        trade: &TokenTrade,
        token: &str,
    ) -> Result<(Value, Grant), TokenError> {
        let refused = TokenError::Refused;
        let mut url = address(&trade.url, client).map_err(refused)?;
        let mut held = client.clone();
        held.insert("accessToken".into(), token.to_owned());
        for (key, value) in &trade.params {
            let value = fill_value(value, &held).map_err(refused)?;
            url.query_pairs_mut().append_pair(key, &value);
        }
        let secret = client.get("clientSecret").cloned().unwrap_or_default();
        let request = self.0.get(url.clone());
        let answer = send(request, url.as_str(), &[token.to_owned(), secret]).await?;
        let mut grant = read_grant(config, &answer).map_err(refused)?;
        grant.renewed_by_itself(config, &answer);
        Ok((answer, grant))
    }

    /// What the person may pick from. One that lacks a field the account needs,
    /// or is not one of `only`, is left out.
    pub(crate) async fn choices(
        &self,
        config: &AccountConfig,
        choose: &AccountChoice,
        client: &Fields,
        token: &str,
    ) -> Result<Vec<Choice>, TokenError> {
        let url = address(&choose.url, client).map_err(TokenError::Refused)?;
        let request = self.0.get(url.clone()).bearer_auth(token);
        let answer = send(request, url.as_str(), &[token.to_owned()]).await?;
        let mut list = &answer;
        for part in choose.items.iter().flat_map(|path| path.split('.')) {
            list = list.get(part).unwrap_or(&Value::Null);
        }
        let paths = config.chosen_paths();
        let one = |item: &Value| {
            let mut only = choose.only.iter();
            if !only.all(|(path, wanted)| at(item, path).as_ref() == Some(wanted)) {
                return None;
            }
            let fields = paths
                .iter()
                .map(|(name, path)| Some((name.clone(), at(item, path)?)))
                .collect::<Option<Fields>>()?;
            let label = at(item, &choose.label)?.chars().take(200).collect();
            Some(Choice { label, fields })
        };
        Ok(list
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(one)
            .collect())
    }

    async fn ask(
        &self,
        config: &AccountConfig,
        client: &Fields,
        mut form: Vec<(&str, String)>,
    ) -> Result<(Value, Grant), TokenError> {
        let refused = TokenError::Refused;
        let url = fill(&config.token_url, client).map_err(refused)?;
        // What must not come back in a message, whatever the provider echoes.
        let mut secrets: Vec<String> = form
            .iter()
            .filter(|(key, _)| !matches!(*key, "grant_type" | "scope" | "redirect_uri"))
            .map(|(_, value)| value.clone())
            .collect();
        let mut request = self.0.post(&url);
        if config.grant != AccountGrant::JwtBearer {
            let id = field(client, "clientId").map_err(refused)?;
            let secret = client.get("clientSecret").map_or("", |s| s.trim());
            secrets.push(secret.to_owned());
            match config.client_auth {
                ClientAuth::Basic => {
                    let pair = format!("{}:{}", encode(id), encode(secret));
                    request =
                        request.header("Authorization", format!("Basic {}", B64.encode(pair)));
                }
                ClientAuth::Body => {
                    form.push(("client_id", id.to_owned()));
                    // A public client (PKCE alone) has no secret.
                    if !secret.is_empty() {
                        form.push(("client_secret", secret.to_owned()));
                    }
                }
            }
        }
        for (key, value) in &config.token_params {
            form.push((key, value.clone()));
        }
        let answer = send(request.form(&form), &url, &secrets).await?;
        let mut grant = read_grant(config, &answer).map_err(refused)?;
        grant.renewed_by_itself(config, &answer);
        Ok((answer, grant))
    }
}

impl Grant {
    /// Where a token renews itself, it stands where a refresh token would, and ends with itself.
    fn renewed_by_itself(&mut self, config: &AccountConfig, answer: &Value) {
        if config.renew.is_some() {
            self.refresh_token = at(answer, "access_token");
            self.refresh_expires_in = self.expires_in;
        }
    }
}

/// `text`, filled from the client connection, as an address.
fn address(text: &str, client: &Fields) -> Result<reqwest::Url, String> {
    let url = fill(text, client)?;
    reqwest::Url::parse(&url).map_err(|e| format!("\"{text}\" is not a URL: {e}"))
}

/// A parameter that is one `{field}` of `held`, or a plain text. The address encodes it, so
/// any value goes.
fn fill_value(text: &str, held: &Fields) -> Result<String, String> {
    match text.strip_prefix('{').and_then(|t| t.strip_suffix('}')) {
        Some(name) => field(held, name).map(str::to_owned),
        None => Ok(text.to_owned()),
    }
}

/// Sends `request` and gives its answer, unless it is a refusal. No message holds one of
/// `secrets`, nor the address beyond its host.
async fn send(
    request: reqwest::RequestBuilder,
    url: &str,
    secrets: &[String],
) -> Result<Value, TokenError> {
    let sent = request.header("Accept", "application/json").send().await;
    let response = sent.map_err(|e| later(url, &e, None))?;
    let status = response.status().as_u16();
    let wait_ms = retry_after(&response);
    let body = read(response).await.map_err(|why| TokenError::Later {
        why: format!("{} {why}", host(url)),
        wait_ms: None,
    })?;
    let answer = parse(&body);
    judge(url, status, wait_ms, &answer, secrets)?;
    Ok(answer)
}

/// Percent-encoding of the pair in `Authorization: Basic` (RFC 6749 §2.3.1).
fn encode(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, b| {
        use std::fmt::Write as _;
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
        out
    })
}

fn host(url: &str) -> String {
    reqwest::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_else(|| "the provider".to_owned())
}

fn later(url: &str, err: &reqwest::Error, wait_ms: Option<u64>) -> TokenError {
    let why = if err.is_timeout() {
        "did not answer in time"
    } else {
        "could not be reached"
    };
    TokenError::Later {
        why: format!("{} {why}", host(url)),
        wait_ms,
    }
}

fn retry_after(response: &reqwest::Response) -> Option<u64> {
    let seconds: u64 = response
        .headers()
        .get("retry-after")?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(seconds.min(86_400) * 1_000)
}

async fn read(mut response: reqwest::Response) -> Result<Vec<u8>, &'static str> {
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| "stopped in the middle of its answer")?
    {
        if body.len() + chunk.len() > MAX_ANSWER {
            return Err("sent an answer too large to be a token");
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// The answer: JSON, else a form (what GitHub sends by default). A token alone in a list
/// (`{"data": [{"access_token": ..}]}`, Instagram's) is that token.
fn parse(body: &[u8]) -> Value {
    if let Ok(value @ (Value::Object(_) | Value::Array(_))) = serde_json::from_slice(body) {
        return match value.pointer("/data/0") {
            Some(one) if one.get("access_token").is_some() && one.get("user_id").is_some() => {
                one.clone()
            }
            _ => value,
        };
    }
    let text = String::from_utf8_lossy(body);
    let mut map = Map::new();
    if text.contains('=')
        && !text.contains('<')
        && let Ok(url) = reqwest::Url::parse(&format!("form:?{text}"))
    {
        for (key, value) in url.query_pairs() {
            map.insert(key.into_owned(), json!(value));
        }
    }
    Value::Object(map)
}

/// Whether the answer is a refusal: a status of 400 or more, or a 200 with an `error` in it.
fn judge(
    url: &str,
    status: u16,
    wait_ms: Option<u64>,
    answer: &Value,
    secrets: &[String],
) -> Result<(), TokenError> {
    let said = answer.get("error").map(|error| match error {
        // Meta: { "type": "OAuthException", "code": 190, "message": ".." }.
        Value::Object(inner) => {
            let text = |key: &str| inner.get(key).and_then(Value::as_str);
            let number = inner.get("code").and_then(Value::as_i64);
            match (text("code"), number, text("type")) {
                (Some(code), ..) => code.to_owned(),
                (None, Some(n), kind) => format!("{} {n}", kind.unwrap_or("error")),
                (None, None, kind) => kind.unwrap_or("error").to_owned(),
            }
        }
        Value::String(code) => code.clone(),
        other => other.to_string(),
    });
    let refused = said
        .as_deref()
        .is_some_and(|e| !e.is_empty() && e != "null");
    if status < 300 && !refused {
        return Ok(());
    }
    let code = said.unwrap_or_default();
    let more = ["error_description", "message", "error_message"]
        .iter()
        .find_map(|key| answer.get(*key).and_then(Value::as_str))
        .or_else(|| answer.pointer("/error/message").and_then(Value::as_str))
        .unwrap_or_default();
    let mut why = format!("{} answered {status}", host(url));
    for part in [code.as_str(), more] {
        if !part.is_empty() {
            why.push_str(": ");
            why.push_str(&part.chars().take(300).collect::<String>());
        }
    }
    for secret in secrets.iter().filter(|s| s.len() >= 4) {
        why = why.replace(secret.as_str(), "[REDACTED]");
    }
    let busy = matches!(status, 408 | 425 | 429 | 500..=599)
        || matches!(
            code.as_str(),
            "temporarily_unavailable" | "server_error" | "ratelimited" | "slow_down"
        )
        || (answer.pointer("/error/fbtrace_id").is_some()
            && META_BUSY.iter().any(|busy| code.ends_with(busy)));
    Err(if GONE.contains(&code.as_str()) {
        TokenError::Gone(why)
    } else if busy {
        TokenError::Later { why, wait_ms }
    } else {
        TokenError::Refused(why)
    })
}

/// A value at `a.b.c`, as text.
fn at(answer: &Value, path: &str) -> Option<String> {
    let mut value = answer;
    for part in path.split('.') {
        value = value.get(part)?;
    }
    match value {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

fn seconds(answer: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter()
        .find_map(|key| at(answer, key))
        .and_then(|text| text.split('.').next().and_then(|n| n.parse().ok()))
        .filter(|n| *n > 0)
}

fn read_grant(config: &AccountConfig, answer: &Value) -> Result<Grant, String> {
    let mut fields = Fields::new();
    for (name, path) in config.field_paths() {
        if path.starts_with("callback.") || path.starts_with("chosen.") {
            continue;
        }
        if let Some(value) = at(answer, &path) {
            fields.insert(name, value);
        }
    }
    let holds_token = config
        .field_paths()
        .iter()
        .any(|(name, path)| path.ends_with("access_token") && fields.contains_key(name));
    let to_choose = config.token_is_chosen() && at(answer, "access_token").is_some();
    if !holds_token && !to_choose {
        return Err(
            "the provider's answer has no access token where \"fields\" looks for it.".into(),
        );
    }
    Ok(Grant {
        fields,
        refresh_token: at(answer, "refresh_token")
            .or_else(|| at(answer, "authed_user.refresh_token")),
        expires_in: seconds(answer, &["expires_in", "authed_user.expires_in"])
            .or_else(|| config.expires_in.and_then(|n| i64::try_from(n).ok())),
        refresh_expires_in: seconds(
            answer,
            &["refresh_token_expires_in", "x_refresh_token_expires_in"],
        ),
        scope: at(answer, "scope").or_else(|| at(answer, "permissions")),
        account: whose(answer),
    })
}

/// Whose account it is: the e-mail in the ID token (it came straight from the provider over TLS,
/// `OpenID` Connect Core §3.1.3.7), else the workspace Slack and Notion name.
fn whose(answer: &Value) -> Option<String> {
    let claims = at(answer, "id_token").and_then(|token| {
        let body = token.split('.').nth(1)?.to_owned();
        serde_json::from_slice::<Value>(&B64_URL.decode(body).ok()?).ok()
    });
    let from_claims = claims.and_then(|claims| {
        ["email", "preferred_username"]
            .iter()
            .find_map(|key| at(&claims, key))
    });
    from_claims
        .or_else(|| at(answer, "team.name"))
        .or_else(|| at(answer, "workspace_name"))
        .map(|text| text.chars().take(200).collect())
}

/// The RS256 assertion of a service account (RFC 7523), good for an hour.
fn assertion(
    config: &AccountConfig,
    client: &Fields,
    audience: &str,
    now: i64,
) -> Result<String, String> {
    let file: Value = match client.get("serviceAccount") {
        Some(text) => serde_json::from_str(text)
            .map_err(|_| "\"serviceAccount\" is not the JSON key file's text.".to_owned())?,
        None => Value::Null,
    };
    let read = |own: &str, in_file: &str| {
        at(&file, in_file).map_or_else(|| field(client, own).map(str::to_owned), Ok)
    };
    let mut claims = json!({
        "iss": read("clientEmail", "client_email")?,
        "aud": audience,
        "iat": now,
        "exp": now + 3_600,
    });
    if !config.scopes.is_empty() {
        claims["scope"] = json!(config.scope());
    }
    // Whom it acts for (a Workspace user, with domain-wide delegation).
    if let Some(subject) = client.get("subject").filter(|s| !s.trim().is_empty()) {
        claims["sub"] = json!(subject.trim());
    }
    let mut header = json!({ "alg": "RS256", "typ": "JWT" });
    if let Some(id) = at(&file, "private_key_id") {
        header["kid"] = json!(id);
    }
    let body = format!(
        "{}.{}",
        B64_URL.encode(header.to_string()),
        B64_URL.encode(claims.to_string())
    );
    let pem = read("privateKey", "private_key")?;
    Ok(format!(
        "{body}.{}",
        B64_URL.encode(sign(&pem, body.as_bytes())?)
    ))
}

fn sign(pem: &str, message: &[u8]) -> Result<Vec<u8>, String> {
    let bad =
        || "the private key is not an RSA key in PKCS#8 (-----BEGIN PRIVATE KEY-----).".to_owned();
    // A key pasted into an environment variable often keeps its line ends as \n.
    let pem = pem.replace("\\n", "\n");
    let body = pem
        .split_once("-----BEGIN PRIVATE KEY-----")
        .and_then(|(_, rest)| rest.split_once("-----END PRIVATE KEY-----"))
        .map(|(body, _)| body.split_whitespace().collect::<String>())
        .ok_or_else(bad)?;
    let der = B64.decode(body).map_err(|_| bad())?;
    let key = RsaKeyPair::from_pkcs8(&der).map_err(|_| bad())?;
    let mut signature = vec![0; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        message,
        &mut signature,
    )
    .map_err(|_| "signing the assertion failed.".to_owned())?;
    Ok(signature)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn fields(pairs: &[(&str, &str)]) -> Fields {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn a_slot_takes_a_plain_value_or_its_default_and_never_another_host() {
        let url = "https://login.microsoftonline.com/{tenant:common}/oauth2/v2.0/token";
        assert!(fill(url, &fields(&[])).unwrap().contains("/common/"));
        assert!(
            fill(url, &fields(&[("tenant", "acme.com")]))
                .unwrap()
                .contains("/acme.com/")
        );
        let shop = "https://{shop}.myshopify.com/admin/oauth/access_token";
        assert!(fill(shop, &fields(&[])).unwrap_err().contains("\"shop\""));
        assert!(fill(shop, &fields(&[("shop", "evil.example/x?")])).is_err());
    }

    #[test]
    fn a_refusal_is_told_apart_and_repeats_no_secret() {
        let url = "https://p.example/token";
        let say = |status, body: Value| {
            judge(url, status, Some(5_000), &body, &["r3fresh".into()]).unwrap_err()
        };
        assert!(matches!(
            say(400, json!({ "error": "invalid_grant", "error_description": "r3fresh was revoked" })),
            TokenError::Gone(why) if !why.contains("r3fresh")
        ));
        assert!(matches!(
            say(401, json!({ "error": "invalid_client" })),
            TokenError::Refused(_)
        ));
        assert!(matches!(
            say(503, json!({})),
            TokenError::Later {
                wait_ms: Some(5_000),
                ..
            }
        ));
        // Slack refuses with a 200.
        assert!(matches!(
            say(
                200,
                json!({ "ok": false, "error": "invalid_refresh_token" })
            ),
            TokenError::Gone(_)
        ));
        assert!(judge(url, 200, None, &json!({ "access_token": "a" }), &[]).is_ok());
    }

    #[test]
    fn meta_says_why_with_a_number() {
        let say = |code: i64| {
            let error = json!({ "type": "OAuthException", "code": code, "message": "Told s3cret", "fbtrace_id": "A" });
            let answer = json!({ "error": error });
            judge("https://g.example/", 400, None, &answer, &["s3cret".into()]).unwrap_err()
        };
        assert!(
            matches!(say(190), TokenError::Gone(why) if why.ends_with("OAuthException 190: Told [REDACTED]"))
        );
        assert!(matches!(say(4), TokenError::Later { .. }));
        assert!(matches!(say(101), TokenError::Refused(_)));
    }

    #[test]
    fn a_token_alone_in_a_list_is_the_token_and_a_list_of_pages_is_not() {
        let one = br#"{"data":[{"access_token":"a","user_id":"7"}]}"#;
        assert_eq!(parse(one)["access_token"], "a");
        let page = br#"{"data":[{"access_token":"a","id":"7","name":"Shop"}]}"#;
        assert_eq!(parse(page)["data"][0]["name"], "Shop");
    }

    #[test]
    fn a_form_answer_is_read_like_json() {
        assert_eq!(
            parse(b"access_token=a%2Bb&expires_in=5")["access_token"],
            "a+b"
        );
        assert_eq!(parse(b"<html>a=b</html>"), json!({}));
    }

    #[test]
    fn the_challenge_is_the_one_of_rfc_7636() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
}
