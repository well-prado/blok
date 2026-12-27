//! What the project is set to (BLOK-450): each setting Studio shows, where its value comes from,
//! and when a new one counts.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use blok_domain::{BlokError, ErrorCategory};
use blok_engine::DEFAULT_REDACT_KEYS;
use blok_server::studio_api::settings::ProjectSettings;
use serde_json::{Value, json};

use crate::commands::release_notes::CURRENT;
use crate::project::{BlokProjectConfig, cli_io};

const NODE: &str = "studio.settings";

/// A setting a person may change from Studio.
struct Known {
    /// Its place in blok.json, with dots.
    key: &'static str,
    /// The variable of the process that wins over the file.
    env: Option<&'static str>,
    dev: Value,
    serve: Value,
    /// `now`, or `published`: only an app that is published does what it says.
    counts: &'static str,
}

fn known() -> Vec<Known> {
    let one = |key, env, dev, serve, counts| Known {
        key,
        env,
        dev,
        serve,
        counts,
    };
    let none = || Value::Null;
    vec![
        one(
            "retention.age",
            Some("BLOK_RETENTION_AGE"),
            json!("30d"),
            json!("30d"),
            "published",
        ),
        one(
            "retention.traces",
            Some("BLOK_TRACE_RETENTION_AGE"),
            none(),
            none(),
            "published",
        ),
        one(
            "observability.keepValues",
            Some("BLOK_KEEP_VALUES"),
            json!("all"),
            json!("none"),
            "now",
        ),
        one("redact", None, json!([]), json!([]), "now"),
        one("neverStore", None, json!([]), json!([]), "now"),
        one("env", None, json!([]), json!([]), "now"),
        one("defaults.timeout", None, none(), none(), "now"),
    ]
}

fn pointer(key: &str) -> String {
    format!("/{}", key.replace('.', "/"))
}

/// blok.json as it is, or nothing of it when it cannot be read.
pub(crate) fn file(dir: &Path) -> Value {
    let raw = std::fs::read_to_string(dir.join("blok.json")).unwrap_or_default();
    serde_json::from_str(&raw).unwrap_or_default()
}

/// The parts of blok.json the process read only as it started, and that differ.
pub(crate) fn needs_restart(started: &Value, now: &Value) -> Vec<&'static str> {
    let part = |config: &Value, key: &str| {
        let mut part = config[key].clone();
        // What each new load of the project reads again.
        let live = match key {
            "observability" => "keepValues",
            "connections" => "accounts",
            _ => "",
        };
        if let Some(part) = part.as_object_mut() {
            part.remove(live);
        }
        // An empty part says what no part says.
        let empty = part.as_object().is_some_and(serde_json::Map::is_empty);
        if empty { Value::Null } else { part }
    };
    let keys = ["observability", "edge", "connections", "realtime"];
    let changed = |key: &&'static str| part(started, key) != part(now, key);
    keys.into_iter().filter(changed).collect()
}

/// Writes `set` into the blok.json of `dir`, leaving the rest of the file as it is.
pub(crate) fn write(dir: &Path, set: &BTreeMap<String, Value>) -> Result<(), BlokError> {
    let refuse =
        |code: &str, why: String| BlokError::new(code, why, NODE, ErrorCategory::Validation);
    let path = dir.join("blok.json");
    let old = std::fs::read_to_string(&path).map_err(|e| cli_io("read blok.json", &e))?;
    let mut config: Value =
        serde_json::from_str(&old).map_err(|e| refuse("invalid_settings", e.to_string()))?;
    for (key, value) in set {
        if !known().iter().any(|known| known.key == key) {
            let why = format!("\"{key}\" is not a setting Studio changes. Change it in blok.json.");
            return Err(refuse("unknown_setting", why));
        }
        put(&mut config, key, value);
    }
    // blok.json says how long traces stay only together with how long runs do.
    if config["retention"].is_object() && config["retention"]["age"].is_null() {
        put(&mut config, "retention.age", &json!("30d"));
    }
    let text = crate::json_merge::merge(&old, &config.to_string())
        .map_err(|e| refuse("invalid_settings", e.to_string()))?;
    std::fs::write(&path, text).map_err(|e| cli_io("write blok.json", &e))?;
    let read = BlokProjectConfig::load(dir);
    let config = read.map_err(|e| refuse("invalid_settings", e.message))?;
    if let Some(timeout) = config.defaults.timeout {
        timeout
            .limits()
            .map_err(|e| refuse("invalid_settings", e))?;
    }
    super::retention::written(dir).map_err(|e| refuse("invalid_settings", e.message))
}

/// Sets `a.b` in `config`; null takes it away, with the part it leaves empty.
fn put(config: &mut Value, key: &str, value: &Value) {
    let (part, name) = key.split_once('.').unwrap_or(("", key));
    if part.is_empty() {
        set(config, name, value);
        return;
    }
    if !config[part].is_object() {
        config[part] = json!({});
    }
    set(&mut config[part], name, value);
    if config[part] == json!({}) {
        set(config, part, &Value::Null);
    }
}

fn set(object: &mut Value, name: &str, value: &Value) {
    if let Some(object) = object.as_object_mut() {
        if value.is_null() {
            object.remove(name);
        } else {
            object.insert(name.to_owned(), value.clone());
        }
    }
}

pub(crate) struct Settings {
    dir: PathBuf,
    /// blok.json as the process read it.
    started: Value,
    /// `sqlite`, `postgres` or `memory`.
    database: &'static str,
    /// Whether the project is edited here.
    edits: bool,
    workers: AtomicBool,
}

impl Settings {
    pub(crate) fn new(dir: &Path, database: &'static str, edits: bool) -> Self {
        Self {
            dir: dir.to_path_buf(),
            started: file(dir),
            database,
            edits,
            workers: AtomicBool::new(false),
        }
    }

    /// Whether the process also runs queues, crons and retries.
    pub(crate) fn runs_workers(&self, on: bool) {
        self.workers.store(on, Relaxed);
    }

    fn one(&self, known: &Known, config: &Value) -> Value {
        let env = known.env.and_then(|name| {
            let value = std::env::var(name).ok().filter(|v| !v.trim().is_empty())?;
            Some((json!(value), name))
        });
        let written = config.pointer(&pointer(known.key)).cloned();
        let default = if self.edits { &known.dev } else { &known.serve };
        let from_env = env.is_some();
        let (value, from) = env
            .or_else(|| written.map(|value| (value, "blok.json")))
            .unwrap_or_else(|| (default.clone(), "default"));
        json!({
            "key": known.key, "value": value, "from": from,
            // What the process was given wins: changing the file would change nothing.
            "editable": self.edits && !from_env,
            "counts": if from_env { "restart" } else { known.counts },
        })
    }
}

impl ProjectSettings for Settings {
    fn read(&self) -> Value {
        let config = file(&self.dir);
        let all: Vec<Value> = known()
            .iter()
            .map(|known| self.one(known, &config))
            .collect();
        json!({
            "app": { "name": config["name"], "version": config["version"] },
            "blok": { "running": CURRENT, "project": config["blok"] },
            "database": self.database,
            "workers": self.workers.load(Relaxed),
            "journalSealed": crate::journal_key::is_set(),
            "alwaysHidden": DEFAULT_REDACT_KEYS,
            "settings": all,
            "restart": needs_restart(&self.started, &config),
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{needs_restart, put};

    #[test]
    fn a_setting_is_put_and_taken_away_with_its_empty_part() {
        let mut config = json!({ "name": "a" });
        put(&mut config, "retention.age", &json!("7d"));
        put(&mut config, "redact", &json!(["cpf"]));
        assert_eq!(
            config,
            json!({ "name": "a", "retention": { "age": "7d" }, "redact": ["cpf"] })
        );
        put(&mut config, "retention.age", &json!(null));
        put(&mut config, "redact", &json!(null));
        assert_eq!(config, json!({ "name": "a" }));
    }

    #[test]
    fn only_what_is_read_at_the_start_asks_for_one() {
        let started = json!({ "observability": { "metrics": [] } });
        let same = json!({ "observability": { "metrics": [], "keepValues": "none" }, "redact": ["a"], "edge": {} });
        assert_eq!(needs_restart(&started, &same), [""; 0]);
        let account = json!({ "observability": { "metrics": [] }, "connections": { "accounts": { "mail": {} } } });
        assert_eq!(needs_restart(&started, &account), [""; 0]);
        let other = json!({ "edge": { "domains": ["a.example"] } });
        assert_eq!(needs_restart(&started, &other), ["observability", "edge"]);
    }
}
