//! The account a catalog connector describes: `connector.json` `"auth"` (CAT-99) says where its
//! provider signs people in and which scopes each Node needs; blok.json gets the ones the app's
//! Nodes use, and no more.

use std::collections::{BTreeMap, BTreeSet};

use blok_domain::BlokError;
use serde::Deserialize;
use serde_json::{Map, Value};

use super::config::{AccountChoice, AccountConfig, CallbackHost, ClientAuth, TokenTrade};

/// The scopes every Node needs, in `"scopes"`.
const EVERY: &str = "*";

/// `"auth"` of a `connector.json`, as far as an account needs it.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Described {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    authorize_url: Option<String>,
    #[serde(default)]
    token_url: String,
    #[serde(default)]
    scopes: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    scope_separator: Option<String>,
    #[serde(default)]
    pkce: Option<bool>,
    #[serde(default)]
    client_auth: ClientAuth,
    #[serde(default)]
    callback_host: Option<CallbackHost>,
    #[serde(default)]
    authorize_params: BTreeMap<String, String>,
    #[serde(default)]
    token_params: BTreeMap<String, String>,
    #[serde(default)]
    expires_in: Option<u64>,
    #[serde(default)]
    fields: BTreeMap<String, String>,
    #[serde(default)]
    values: BTreeMap<String, String>,
    #[serde(default)]
    exchange: Option<TokenTrade>,
    #[serde(default)]
    renew: Option<TokenTrade>,
    #[serde(default)]
    choose: Option<AccountChoice>,
}

fn invalid(message: String) -> BlokError {
    BlokError::invalid_input(message, "cli.connections")
}

/// The provider of a connector's first connection, which names the OAuth client's connection.
pub(crate) fn provider_of(connector: &Value) -> Option<&str> {
    let connections = connector.get("connections")?.as_object()?;
    connections.values().next()?.get("provider")?.as_str()
}

/// The fields the client connection of an account of `connector` holds, each with whether it may
/// be left out: the OAuth client's own, and what the provider's addresses read from it
/// (`{field}`, `{field:default}`). `None` when nobody signs in to the connector.
pub(crate) fn client_fields(connector: &Value) -> Option<Vec<(String, bool)>> {
    let auth = connector.get("auth")?;
    if auth["type"] != "oauth2" {
        return None;
    }
    let mut fields = vec![
        ("clientId".to_owned(), false),
        ("clientSecret".to_owned(), false),
    ];
    for address in ["authorizeUrl", "tokenUrl"] {
        let parts = auth[address]
            .as_str()
            .unwrap_or_default()
            .split('{')
            .skip(1);
        for part in parts.filter_map(|part| part.split_once('}').map(|(inside, _)| inside)) {
            let (name, optional) = match part.split_once(':') {
                Some((name, _)) => (name, true),
                None => (part, false),
            };
            if !fields.iter().any(|(known, _)| known == name) {
                fields.push((name.to_owned(), optional));
            }
        }
    }
    Some(fields)
}

/// The name of the client connection when nobody chose one.
pub(crate) fn client_name(connector: &Value) -> String {
    let own = connector["name"].as_str().unwrap_or_default();
    format!("{}-app", provider_of(connector).unwrap_or(own))
}

/// The account `connector` describes, on the OAuth client `client`, for the Nodes `uses` tells.
pub(crate) fn account(
    connector: &Value,
    client: &str,
    uses: &dyn Fn(&str) -> bool,
) -> Result<AccountConfig, BlokError> {
    let name = connector["name"].as_str().unwrap_or_default();
    let auth = connector.get("auth").cloned().unwrap_or(Value::Null);
    if auth["type"] != "oauth2" {
        return Err(invalid(format!(
            "Connector {name} is not signed in to by OAuth in this catalog: keep its key with `blokctl connection add`, or write the account in blok.json \"connections\".\"accounts\" by hand."
        )));
    }
    let auth: Described = serde_json::from_value(auth)
        .map_err(|e| invalid(format!("The \"auth\" of connector {name}: {e}")))?;
    debug_assert_eq!(auth.kind, "oauth2");
    let mut scopes = BTreeSet::new();
    for (node, wanted) in &auth.scopes {
        if node == EVERY || uses(node) {
            scopes.extend(wanted.iter().cloned());
        }
    }
    Ok(AccountConfig {
        client: client.to_owned(),
        authorize_url: auth.authorize_url,
        token_url: auth.token_url,
        scopes: scopes.into_iter().collect(),
        scope_separator: auth.scope_separator,
        pkce: auth.pkce,
        client_auth: auth.client_auth,
        callback_host: auth.callback_host,
        authorize_params: auth.authorize_params,
        token_params: auth.token_params,
        expires_in: auth.expires_in,
        fields: auth.fields,
        values: auth.values,
        exchange: auth.exchange,
        renew: auth.renew,
        choose: auth.choose,
        ..AccountConfig::default()
    })
}

/// One account for two connectors of the same provider (Gmail and Google Sheets).
pub(crate) fn join(one: AccountConfig, other: AccountConfig) -> Result<AccountConfig, BlokError> {
    if one.authorize_url != other.authorize_url || one.token_url != other.token_url {
        return Err(invalid(
            "These connectors sign in at different places: connect an account for each.".into(),
        ));
    }
    let steps = |a: &AccountConfig| (a.exchange.clone(), a.renew.clone(), a.choose.clone());
    if steps(&one) != steps(&other) {
        return Err(invalid(
            "These connectors get their tokens in different ways: connect an account for each."
                .into(),
        ));
    }
    let mut joined = one;
    let scopes: BTreeSet<String> = joined.scopes.drain(..).chain(other.scopes).collect();
    joined.callback_host = joined.callback_host.or(other.callback_host);
    joined.scopes = scopes.into_iter().collect();
    joined.authorize_params.extend(other.authorize_params);
    joined.token_params.extend(other.token_params);
    joined.fields.extend(other.fields);
    joined.values.extend(other.values);
    Ok(joined)
}

/// The Node ids of a connector in the catalog's index.
pub(crate) fn nodes_of(connector: &Value) -> Vec<&str> {
    let nodes = connector["nodes"].as_array().into_iter().flatten();
    nodes
        .filter_map(|node| node.as_str().or_else(|| node.as_object().and_then(id)))
        .collect()
}

fn id(node: &Map<String, Value>) -> Option<&str> {
    node.get("id").and_then(Value::as_str)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn google(name: &str, scopes: &Value) -> Value {
        json!({
            "name": name,
            "connections": { name: { "provider": "google" } },
            "nodes": [{ "id": format!("{name}/read@1") }, { "id": format!("{name}/send@1") }],
            "auth": {
                "type": "oauth2", "authorizeUrl": "https://a.example/auth",
                "tokenUrl": "https://a.example/token", "refresh": "keeps", "pkce": true,
                "expiresIn": 3600, "scopes": scopes,
                "authorizeParams": { "access_type": "offline" },
            },
        })
    }

    #[test]
    fn an_account_asks_only_for_what_the_app_uses() {
        let mail = google(
            "mail",
            &json!({ "*": ["email"], "mail/read@1": ["mail.read"], "mail/send@1": ["mail.send"] }),
        );
        assert_eq!(provider_of(&mail), Some("google"));
        assert_eq!(nodes_of(&mail), ["mail/read@1", "mail/send@1"]);
        let read = account(&mail, "google-app", &|node| node == "mail/read@1").unwrap();
        assert_eq!(read.scopes, ["email", "mail.read"]);
        assert_eq!(read.problems("mail"), Vec::<String>::new());
        let sheets = google("sheets", &json!({ "sheets/read@1": ["sheets"] }));
        let both = join(read, account(&sheets, "google-app", &|_| true).unwrap()).unwrap();
        assert_eq!(both.scopes, ["email", "mail.read", "sheets"]);
    }

    #[test]
    fn the_client_connection_holds_what_the_addresses_read() {
        let mut shop = google("shop", &json!({}));
        shop["auth"]["authorizeUrl"] = json!("https://{shop}.example/{tenant:common}/auth");
        shop["auth"]["tokenUrl"] = json!("https://{shop}.example/token");
        let fields = client_fields(&shop).unwrap();
        let fields: Vec<_> = fields
            .iter()
            .map(|(name, may)| (name.as_str(), *may))
            .collect();
        let own = [("clientId", false), ("clientSecret", false)];
        assert_eq!(fields[..2], own);
        assert_eq!(fields[2..], [("shop", false), ("tenant", true)]);
        assert_eq!(client_name(&shop), "google-app");
        assert_eq!(client_fields(&json!({ "auth": { "type": "key" } })), None);
    }

    #[test]
    fn a_connector_with_a_key_is_not_an_account() {
        let stripe = json!({ "name": "stripe", "auth": { "type": "key" } });
        let err = account(&stripe, "x", &|_| true).unwrap_err();
        assert!(err.message.contains("connection add"));
    }
}
