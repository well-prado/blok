//! The `cloud` connection store (CLOUD-21, ADR 0055 §2): BLOK Cloud keeps the app's `follow`
//! connections and the app fetches them per call, through the cache.
//!
//! `GET ${BLOK_CONNECTIONS_URL}/v1/runtime/connections` lists them at boot, and
//! `GET .../v1/runtime/connections/<name>` fetches one on a cache miss, both with
//! `Authorization: Bearer ${BLOK_CONNECTIONS_TOKEN}`, `X-Blok-Reader: <run id>:<step>` and
//! `X-Blok-Replica: <host>`. An answer is `{"name", "version", "fields": {..}}` (the list:
//! `{"connections": [..]}`); 404 means the cloud store does not hold it, so the env store's
//! (pinned) value serves. The control plane logs each fetch where it unseals the value.

use std::collections::BTreeMap;
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::SecretReader;
use serde_json::Value;

use super::{Backend, Resolved, unavailable};

pub(crate) const URL_ENV: &str = "BLOK_CONNECTIONS_URL";
pub(crate) const TOKEN_ENV: &str = "BLOK_CONNECTIONS_TOKEN";
const TIMEOUT: Duration = Duration::from_secs(5);

/// The control plane's connections endpoint for this app.
pub(crate) struct CloudStore {
    base: String,
    token: String,
    replica: String,
    client: reqwest::Client,
}

impl std::fmt::Debug for CloudStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CloudStore")
            .field("base", &self.base)
            .finish_non_exhaustive()
    }
}

impl CloudStore {
    pub(crate) fn from_env(
        env: &dyn Fn(&str) -> Option<String>,
        replica: String,
    ) -> Result<Self, BlokError> {
        let get = |name: &str| {
            env(name).filter(|v| !v.trim().is_empty()).ok_or_else(|| {
                BlokError::new(
                    "connection_store_unavailable",
                    format!("blok.json \"connections\": {{ \"store\": \"cloud\" }} needs {URL_ENV} and {TOKEN_ENV} (BLOK Cloud sets both); {name} is not set."),
                    "cli.connections",
                    ErrorCategory::Configuration,
                )
            })
        };
        Self::new(&get(URL_ENV)?, &get(TOKEN_ENV)?, replica)
    }

    pub(crate) fn new(base: &str, token: &str, replica: String) -> Result<Self, BlokError> {
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .build()
            .map_err(|e| unavailable(format!("No HTTP client: {e}")))?;
        Ok(Self {
            base: base.trim().trim_end_matches('/').to_owned(),
            token: token.trim().to_owned(),
            replica,
            client,
        })
    }

    fn request(&self, url: reqwest::Url, reader: &str) -> reqwest::RequestBuilder {
        self.client
            .get(url)
            .bearer_auth(&self.token)
            .header("X-Blok-Reader", reader)
            .header("X-Blok-Replica", &self.replica)
    }

    fn url(&self, name: Option<&str>) -> Result<reqwest::Url, BlokError> {
        let mut url = reqwest::Url::parse(&format!("{}/v1/runtime/connections", self.base))
            .map_err(|e| unavailable(format!("{URL_ENV} is not a URL: {e}")))?;
        if let Some(name) = name
            && let Ok(mut segments) = url.path_segments_mut()
        {
            segments.push(name);
        }
        Ok(url)
    }

    /// Every connection the cloud store holds for this app (the boot list).
    pub(crate) async fn list(&self) -> Result<Vec<(String, Resolved)>, BlokError> {
        let response = self
            .request(self.url(None)?, "boot")
            .send()
            .await
            .map_err(|e| unavailable(format!("The cloud connection store did not answer: {e}")))?;
        let body = read_ok(response).await?.unwrap_or(Value::Null);
        Ok(body
            .get("connections")
            .and_then(Value::as_array)
            .map(|list| list.iter().filter_map(parse_connection).collect())
            .unwrap_or_default())
    }
}

/// The body of a 2xx answer, `None` on 404, an error for anything else.
async fn read_ok(response: reqwest::Response) -> Result<Option<Value>, BlokError> {
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(unavailable(format!(
            "The cloud connection store answered {status}."
        )));
    }
    response
        .json::<Value>()
        .await
        .map(Some)
        .map_err(|e| unavailable(format!("The cloud connection store sent no JSON: {e}")))
}

fn parse_connection(value: &Value) -> Option<(String, Resolved)> {
    let name = value.get("name")?.as_str()?.to_owned();
    let version = value.get("version").and_then(Value::as_i64).unwrap_or(0);
    let fields: BTreeMap<String, String> = value
        .get("fields")?
        .as_object()?
        .iter()
        .map(|(k, v)| match v {
            Value::String(s) => (k.clone(), s.clone()),
            other => (k.clone(), other.to_string()),
        })
        .collect();
    Some((name, Resolved { version, fields }))
}

#[async_trait]
impl Backend for CloudStore {
    async fn fetch(
        &self,
        name: &str,
        reader: &SecretReader,
    ) -> Result<Option<Resolved>, BlokError> {
        let response = self
            .request(self.url(Some(name))?, &reader.label())
            .send()
            .await
            .map_err(|e| unavailable(format!("The cloud connection store did not answer: {e}")))?;
        Ok(read_ok(response)
            .await?
            .as_ref()
            .and_then(parse_connection)
            .map(|(_, resolved)| resolved))
    }
}
