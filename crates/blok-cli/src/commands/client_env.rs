//! A project's variables as the panel holds them (`GET /v1/projects/:id/settings`), and the
//! `client/.env.production.local` an upload carries, from which Vite reads the `VITE_*` ones
//! (CLOUD-315). The panel writes the same file for a commit it builds; an upload is the CLI's.

use std::collections::BTreeMap;

use blok_domain::BlokError;
use serde_json::Value;

/// Where Vite reads a production build's values that win over the repository's.
pub const FILE: &str = "client/.env.production.local";

/// The variables the next deploy has: the plain ones with their values, and the secrets' names.
pub fn next_deploy(settings: &Value) -> (BTreeMap<String, String>, Vec<String>) {
    let list = |v: &Value| v["env"].as_array().cloned().unwrap_or_default();
    let mut all: BTreeMap<String, Value> = BTreeMap::new();
    for e in list(settings).into_iter().chain(list(&settings["pending"])) {
        let key = e["key"].as_str().unwrap_or_default().to_owned();
        if e["remove"] == true {
            all.remove(&key);
        } else {
            all.insert(key, e);
        }
    }
    let (secrets, plain): (Vec<_>, Vec<_>) =
        all.into_iter().partition(|(_, e)| e["kind"] == "secret");
    let value = |e: &Value| e["value"].as_str().unwrap_or_default().to_owned();
    (
        plain.into_iter().map(|(k, e)| (k, value(&e))).collect(),
        secrets.into_iter().map(|(k, _)| k).collect(),
    )
}

/// The file's text for the `VITE_*` among `vars`, `None` when there is none.
pub fn vite_file(vars: &BTreeMap<String, String>) -> Result<Option<String>, BlokError> {
    let mut text = String::new();
    for (key, value) in vars.iter().filter(|(k, _)| k.starts_with("VITE_")) {
        text.push_str(&line(key, value)?);
        text.push('\n');
    }
    Ok((!text.is_empty()).then_some(text))
}

/// Quoted with a mark the value lacks, `$` escaped from Vite's expansion. Double quotes come last:
/// inside them `\n` reads as a new line.
fn line(key: &str, value: &str) -> Result<String, BlokError> {
    let text = value.replace('$', "\\$");
    let escapes = text.contains("\\n") || text.contains("\\r");
    ['\'', '`', '"']
        .into_iter()
        .find(|q| !text.contains(*q) && (*q != '"' || !escapes))
        .map(|q| format!("{key}={q}{text}{q}"))
        .ok_or_else(|| {
            super::cloud_api::cloud_error(format!(
                "{key} mixes every kind of quote: the page's build cannot read it"
            ))
        })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_client_gets_the_next_deploys_vite_values_and_never_a_secret() {
        let settings = json!({
            "env": [
                { "key": "VITE_API", "kind": "variable", "value": "https://old.example" },
                { "key": "VITE_GONE", "kind": "variable", "value": "x" },
                { "key": "VITE_TOKEN", "kind": "secret", "set": true },
                { "key": "API_URL", "kind": "variable", "value": "y" }
            ],
            "pending": { "env": [
                { "key": "VITE_API", "kind": "variable", "value": "US$ 1 it's" },
                { "key": "VITE_GONE", "remove": true }
            ] }
        });
        let (plain, secrets) = next_deploy(&settings);
        assert_eq!(secrets, ["VITE_TOKEN"]);
        assert_eq!(
            vite_file(&plain).unwrap().unwrap(),
            "VITE_API=`US\\$ 1 it's`\n"
        );
        assert_eq!(
            next_deploy(&json!({ "env": [], "pending": null })).0.len(),
            0
        );
    }

    #[test]
    fn a_value_no_quote_can_hold_is_refused() {
        assert!(line("VITE_X", "'`\"").is_err());
        assert!(line("VITE_X", "'` C:\\new").is_err());
        assert!(vite_file(&BTreeMap::new()).unwrap().is_none());
    }
}
