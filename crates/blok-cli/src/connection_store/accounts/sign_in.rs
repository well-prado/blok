//! From the code a provider sends back with the person to the account's row. Some services need
//! more than the code: a trade for a token that lasts, or the person's pick among several (a
//! Facebook Page), asked on a page of its own before anything is connected.

use std::collections::BTreeMap;

use blok_domain::BlokError;
use blok_server::studio_api::v1::connections::Choosing;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::config::AccountConfig;
use super::provider::{Choice, Fields, Grant};
use super::store::Login;
use super::{Accounts, LOGIN_MS, now_ms, random, refused_sign_in, sha256_hex};

/// A sign-in that waits for the person's pick, sealed in its row like the rest of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pending {
    /// The sign-in it goes on with: whoever started that one waits for its outcome.
    pub ticket: String,
    pub grant: Grant,
    pub choices: Vec<Choice>,
}

/// What `answer` calls the token.
fn token_of(answer: &Value) -> &str {
    answer["access_token"].as_str().unwrap_or_default()
}

fn picked(config: &AccountConfig, grant: &Grant, choice: &Choice) -> Grant {
    let mut grant = grant.clone();
    grant.fields.extend(choice.fields.clone());
    grant.account = Some(choice.label.clone());
    if config.token_is_chosen() {
        // Its end and its renewal were those of the person's token.
        grant.expires_in = None;
        grant.refresh_token = None;
        grant.refresh_expires_in = None;
    }
    grant
}

impl Accounts {
    /// Ends a sign-in with what came back, or says what the person must still pick.
    pub(super) async fn sign_in(
        &self,
        name: &str,
        actor: &str,
        ticket: &str,
        login: &Login,
        query: &BTreeMap<String, String>,
    ) -> Result<Option<Choosing>, String> {
        let config = self.config(name).map_err(|e| e.message)?;
        if let Some(pending) = &login.pending {
            let choice = query
                .get("choice")
                .and_then(|n| n.parse::<usize>().ok())
                .and_then(|n| pending.choices.get(n))
                .ok_or("That is not one of the choices. Start again.")?;
            let grant = picked(config, &pending.grant, choice);
            return self.connected(name, &grant, config, actor).await;
        }
        if let Some(error) = query.get("error") {
            let more = query.get("error_description").map_or("", String::as_str);
            let said: String = format!("{error} {more}").chars().take(300).collect();
            return Err(format!("The provider did not connect it: {}", said.trim()));
        }
        let code = query.get("code").ok_or("The provider sent no code back.")?;
        let client = self.client(name, config).await.map_err(|e| e.message)?;
        let (token, mut grant) = self.first_token(name, config, &client, code, login).await?;
        for (field, path) in config.field_paths() {
            let sent = path
                .strip_prefix("callback.")
                .and_then(|key| query.get(key));
            if let Some(value) = sent {
                grant.fields.insert(field, value.clone());
            }
        }
        let Some(choose) = &config.choose else {
            return self.connected(name, &grant, config, actor).await;
        };
        let asked = self.http.choices(config, choose, &client, &token).await;
        let choices = asked.map_err(|error| refused_sign_in(name, error).message)?;
        match choices.as_slice() {
            [] => Err("The provider lists nothing this account may use. Sign in again as somebody who may use it, and allow it there.".into()),
            [only] => {
                let grant = picked(config, &grant, only);
                self.connected(name, &grant, config, actor).await
            }
            _ => {
                let pending = Pending { ticket: ticket.to_owned(), grant, choices };
                let asked = self.ask_which(name, actor, login, pending).await;
                asked.map(Some).map_err(|e| e.message)
            }
        }
    }

    async fn connected(
        &self,
        name: &str,
        grant: &Grant,
        config: &AccountConfig,
        actor: &str,
    ) -> Result<Option<Choosing>, String> {
        let written = self.write(name, grant, config, actor).await;
        written.map(|()| None).map_err(|e| e.message)
    }

    /// The code's token, or the one it is exchanged for.
    async fn first_token(
        &self,
        name: &str,
        config: &AccountConfig,
        client: &Fields,
        code: &str,
        login: &Login,
    ) -> Result<(String, Grant), String> {
        let said = |error| refused_sign_in(name, error).message;
        let asked = self
            .http
            .code(config, client, code, &login.redirect_uri, &login.verifier);
        let (answer, first) = asked.await.map_err(said)?;
        let Some(trade) = &config.exchange else {
            return Ok((token_of(&answer).to_owned(), first));
        };
        let asked = self.http.trade(config, client, trade, token_of(&answer));
        let (answer, mut grant) = asked.await.map_err(said)?;
        for (field, value) in first.fields {
            grant.fields.entry(field).or_insert(value);
        }
        grant.scope = grant.scope.or(first.scope);
        Ok((token_of(&answer).to_owned(), grant))
    }

    async fn ask_which(
        &self,
        name: &str,
        actor: &str,
        login: &Login,
        pending: Pending,
    ) -> Result<Choosing, BlokError> {
        let state = random()?;
        let options = pending.choices.iter().map(|c| c.label.clone()).collect();
        let next = Login {
            pending: Some(pending),
            ..login.clone()
        };
        self.rows
            .start_login(name, &sha256_hex(&state), &next, actor, now_ms() + LOGIN_MS)
            .await?;
        Ok(Choosing { state, options })
    }
}
