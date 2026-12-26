//! `blok.json` `"connections": { "accounts": { "gmail": { .. } } }`: a connection whose access
//! token BLOK gets and renews by OAuth 2.0 (BLOK-414). What is written here is not secret; the
//! client's id and secret are in the ordinary connection `client` names.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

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

    /// The connection's fields and where each comes from.
    pub fn field_paths(&self) -> BTreeMap<String, String> {
        if self.fields.is_empty() {
            return BTreeMap::from([("accessToken".to_owned(), "access_token".to_owned())]);
        }
        self.fields.clone()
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
