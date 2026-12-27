//! `blok.json` `"connections": { "accounts": { "gmail": { .. } } }`: a connection whose access
//! token BLOK gets and renews by OAuth 2.0 (BLOK-414). What is written here is not secret; the
//! client's id and secret are in the ordinary connection `client` names.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Before the path, in `fields`, of something the person picked.
const CHOSEN: &str = "chosen.";

/// How the access token is obtained.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountGrant {
    /// A person signs in at the provider and consents (RFC 6749 §4.1).
    #[default]
    AuthorizationCode,
    /// The app's own credentials, with no person (RFC 6749 §4.4).
    ClientCredentials,
    /// A signed assertion, as a Google service account does (RFC 7523).
    JwtBearer,
}

/// Where the client's id and secret go in a token request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ClientAuth {
    /// `client_id` and `client_secret` in the form.
    #[default]
    Body,
    /// `Authorization: Basic`.
    Basic,
}

/// The names of this machine a provider may take in the address a person comes back to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CallbackHost {
    #[serde(rename = "localhost")]
    Localhost,
    #[serde(rename = "127.0.0.1")]
    Ip,
}

/// A request that gives a token for a token, where a service has no refresh token (Meta).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TokenTrade {
    /// Asked with GET; takes `{field}` as `authorizeUrl` does.
    pub url: String,
    /// Its parameters: `{accessToken}` is the token at hand, `{field}` reads the client
    /// connection.
    pub params: BTreeMap<String, String>,
}

/// What the person picks once signed in: a Facebook Page, one of several organizations.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountChoice {
    /// Asked with GET and the token as `Authorization: Bearer`.
    pub url: String,
    /// Where the answer keeps the list (`data`); the answer itself when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<String>,
    /// The path, in one of them, of the name the person knows it by.
    pub label: String,
    /// The ones to show, by a path and the value it must have (`product`: `harvest`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub only: BTreeMap<String, String>,
}

/// One account.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AccountConfig {
    /// The connection with the OAuth client: `clientId` and `clientSecret`, or, for
    /// `jwt_bearer`, `serviceAccount` (Google's JSON key) or `clientEmail` and `privateKey`.
    pub client: String,
    #[serde(default, skip_serializing_if = "is_code")]
    pub grant: AccountGrant,
    /// Where the person signs in. `{field}` or `{field:default}` reads the client connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authorize_url: Option<String>,
    pub token_url: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    /// Between scopes; a space when unset (Slack and Shopify take a comma).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_separator: Option<String>,
    /// Whether the sign-in uses PKCE S256; true when unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pkce: Option<bool>,
    #[serde(default, skip_serializing_if = "is_body")]
    pub client_auth: ClientAuth,
    /// This machine's name in the address the person comes back to, `localhost` when unset:
    /// Spotify refuses that one and takes `127.0.0.1` (BLOK-474).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_host: Option<CallbackHost>,
    /// More parameters of the sign-in address (`access_type`, `prompt`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub authorize_params: BTreeMap<String, String>,
    /// More parameters of every token request (`audience`, `resource`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub token_params: BTreeMap<String, String>,
    /// Seconds a token lasts, when the provider's answer does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_in: Option<u64>,
    /// The connection's fields, each a path in the token answer (`access_token`,
    /// `instance_url`, `authed_user.access_token`) or, as `callback.<name>`, a parameter the
    /// provider sent back with the person. `{ "accessToken": "access_token" }` when empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, String>,
    /// Fields every token of this account goes with, not secret (`apiBase`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, String>,
    /// Asked right after the sign-in: a token that lasts in place of the first one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exchange: Option<TokenTrade>,
    /// How a token renews itself, where the service has no refresh token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub renew: Option<TokenTrade>,
    /// What the person picks after signing in; `chosen.<path>` in `fields` reads it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub choose: Option<AccountChoice>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_code(grant: &AccountGrant) -> bool {
    *grant == AccountGrant::AuthorizationCode
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_body(auth: &ClientAuth) -> bool {
    *auth == ClientAuth::Body
}

impl AccountConfig {
    /// Whether BLOK gets the first token without a person.
    pub fn is_machine(&self) -> bool {
        self.grant != AccountGrant::AuthorizationCode
    }

    /// The scopes as the provider takes them.
    pub fn scope(&self) -> String {
        self.scopes
            .join(self.scope_separator.as_deref().unwrap_or(" "))
    }

    /// `origin`, with this machine named as the provider takes it; any other address as it is.
    pub fn callback_origin(&self, origin: &str) -> String {
        let origin = origin.trim_end_matches('/');
        let port = match (self.callback_host, origin.strip_prefix("http://localhost")) {
            (Some(CallbackHost::Ip), Some(port)) if port.is_empty() || port.starts_with(':') => {
                port
            }
            _ => return origin.to_owned(),
        };
        format!("http://127.0.0.1{port}")
    }

    /// The connection's fields and where each comes from.
    pub fn field_paths(&self) -> BTreeMap<String, String> {
        if self.fields.is_empty() {
            return BTreeMap::from([("accessToken".to_owned(), "access_token".to_owned())]);
        }
        self.fields.clone()
    }

    /// The fields read from what the person picked, and where in it each is.
    pub fn chosen_paths(&self) -> BTreeMap<String, String> {
        self.field_paths()
            .into_iter()
            .filter_map(|(name, path)| Some((name, path.strip_prefix(CHOSEN)?.to_owned())))
            .collect()
    }

    /// Whether the token itself comes with what the person picks (a Page's token).
    pub fn token_is_chosen(&self) -> bool {
        let mut paths = self.chosen_paths().into_values();
        paths.any(|path| path.ends_with("access_token"))
    }

    fn trade_problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        for (key, trade) in [("exchange", &self.exchange), ("renew", &self.renew)] {
            let Some(trade) = trade else { continue };
            if !secure(&trade.url) {
                out.push(format!("{key}.url \"{}\" must be https.", trade.url));
            }
            if !trade.params.values().any(|v| v.contains("{accessToken}")) {
                out.push(format!("{key}.params must send \"{{accessToken}}\"."));
            }
        }
        let chosen = !self.chosen_paths().is_empty();
        match &self.choose {
            Some(choose) if !secure(&choose.url) => {
                out.push(format!("choose.url \"{}\" must be https.", choose.url));
            }
            Some(_) if !chosen => {
                out.push("\"choose\" needs a field that reads it, such as \"chosen.id\".".into());
            }
            None if chosen => {
                out.push("a field reads \"chosen.\", and there is no \"choose\".".into());
            }
            _ => {}
        }
        if self.renew.is_some() && self.token_is_chosen() {
            out.push("\"renew\" cannot renew a token that comes with what was chosen.".into());
        }
        let any = self.exchange.is_some() || self.renew.is_some() || self.choose.is_some();
        if any && self.is_machine() {
            out.push("\"exchange\", \"renew\" and \"choose\" are for authorization_code.".into());
        }
        out
    }

    /// What is wrong with it, for `blokctl check` and before any request leaves.
    pub fn problems(&self, name: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut say =
            |why: String| out.push(format!("blok.json connections.accounts.{name}: {why}"));
        if self.client.trim().is_empty() {
            say("\"client\" must name the connection that holds clientId and clientSecret.".into());
        }
        if self.client == name {
            say("\"client\" cannot be the account itself; keep the OAuth client in a connection of its own.".into());
        }
        match &self.authorize_url {
            Some(url) if !secure(url) => say(format!("authorizeUrl \"{url}\" must be https.")),
            None if !self.is_machine() => {
                say("authorization_code needs an \"authorizeUrl\".".into());
            }
            _ => {}
        }
        if !secure(&self.token_url) {
            say(format!("tokenUrl \"{}\" must be https.", self.token_url));
        }
        self.trade_problems().into_iter().for_each(&mut say);
        let reserved = [
            "client_id",
            "client_secret",
            "code",
            "code_challenge",
            "code_challenge_method",
            "code_verifier",
            "grant_type",
            "redirect_uri",
            "refresh_token",
            "response_type",
            "scope",
            "state",
        ];
        for key in self.authorize_params.keys().chain(self.token_params.keys()) {
            if reserved.contains(&key.as_str()) {
                say(format!(
                    "\"{key}\" is written by BLOK; take it out of the extra parameters."
                ));
            }
        }
        out
    }
}

/// `https`, or `http` on this machine (a stand-in for a provider in tests).
fn secure(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return url.starts_with("https://");
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority
        .rsplit_once(':')
        .map_or(authority, |(host, _)| host);
    matches!(host, "localhost" | "127.0.0.1" | "[::1]")
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn google() -> AccountConfig {
        serde_json::from_value(serde_json::json!({
            "client": "google",
            "authorizeUrl": "https://accounts.google.com/o/oauth2/v2/auth",
            "tokenUrl": "https://oauth2.googleapis.com/token",
            "scopes": ["a", "b"]
        }))
        .unwrap()
    }

    #[test]
    fn a_plain_account_has_no_problem_and_the_usual_field() {
        let account = google();
        assert_eq!(account.problems("gmail"), Vec::<String>::new());
        assert_eq!(account.scope(), "a b");
        assert_eq!(account.field_paths()["accessToken"], "access_token");
    }

    #[test]
    fn a_person_comes_back_to_this_machine_by_the_name_the_provider_takes() {
        let mut account = google();
        assert_eq!(
            account.callback_origin("http://localhost:3000/"),
            "http://localhost:3000"
        );
        account.callback_host = serde_json::from_str("\"127.0.0.1\"").unwrap();
        for (origin, back) in [
            ("http://localhost:3000", "http://127.0.0.1:3000"),
            ("http://localhost", "http://127.0.0.1"),
            ("https://app.example.com", "https://app.example.com"),
            ("http://localhost.example", "http://localhost.example"),
        ] {
            assert_eq!(account.callback_origin(origin), back);
        }
    }

    #[test]
    fn a_trade_or_a_choice_that_cannot_work_is_named() {
        let mut account = google();
        let trade = |url: &str, value: &str| TokenTrade {
            url: url.into(),
            params: BTreeMap::from([("access_token".into(), value.into())]),
        };
        account.renew = Some(trade("https://g.example/renew", "{accessToken}"));
        assert_eq!(account.problems("page"), Vec::<String>::new());
        account.exchange = Some(trade("http://g.example/x", "fixed"));
        assert_eq!(account.problems("page").len(), 2);
        account.exchange = None;
        account
            .fields
            .insert("accessToken".into(), "chosen.access_token".into());
        // Nothing to choose from, and a chosen token is not the one `renew` holds.
        assert_eq!(account.problems("page").len(), 2);
    }

    #[test]
    fn what_would_leak_or_never_work_is_named() {
        let mut account = google();
        account.token_url = "http://evil.example/token".into();
        account.authorize_url = Some("http://localhost.evil.example/a".into());
        account.client = "gmail".into();
        account.authorize_params.insert("state".into(), "x".into());
        assert_eq!(account.problems("gmail").len(), 4);
        account.token_url = "http://127.0.0.1:9/token".into();
        assert!(
            !account
                .problems("gmail")
                .iter()
                .any(|p| p.contains("tokenUrl"))
        );
    }
}
