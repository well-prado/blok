//! A project as its last release has it (BLOK-449), for a Studio with no folder of it: the
//! workflows and nodes, and what the few files kept with their text say (BLOK-558). A release of an
//! older BLOK has no such text, and one of a newer may say what this one does not read: both open.

use std::collections::BTreeMap;

use blok_domain::{AiConfig, BlokError, ConnectionBudget, NodeContract, Workflow};
use blok_engine::releases::{Kept, PartKind, Releases};
use blok_registry::BlokLockfile;
use blok_server::studio_api::fleet::Keeps;
use blok_server::studio_api::{WorkflowSource, WorkflowSources};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::project::{ProjectConnectionsConfig, ProjectObservabilityConfig};

/// What the last release of a project had.
#[derive(Default)]
pub(super) struct Published {
    pub(super) release: Option<i64>,
    pub(super) workflows: Vec<(String, Workflow)>,
    pub(super) sources: WorkflowSources,
    pub(super) contracts: Vec<NodeContract>,
    /// The text of each dashboard, by name.
    pub(super) dashboards: BTreeMap<String, String>,
    pub(super) lock: BlokLockfile,
    /// `blok.json`; null when the release did not keep its text.
    manifest: Value,
    has_rules: bool,
}

impl Published {
    pub(super) async fn read(releases: &Releases) -> Result<Self, BlokError> {
        let mut read = Self::default();
        let Some((number, parts)) = releases.last().await? else {
            return Ok(read);
        };
        read.release = Some(number);
        for (kept, mut body) in parts {
            match kept.kind {
                PartKind::Workflow => read.workflow(kept, &mut body),
                PartKind::Node => {
                    let contract = serde_json::from_value(body["contract"].take());
                    read.contracts.extend(contract.ok());
                }
                PartKind::File => read.file(&kept.id, body["text"].take()),
            }
        }
        Ok(read)
    }

    /// One a newer BLOK wrote, with something this one does not know, is left out.
    fn workflow(&mut self, kept: Kept, body: &mut Value) {
        let Ok(workflow) = serde_json::from_value(body["definition"].take()) else {
            eprintln!("[blok-studio] a workflow was left out: this BLOK does not read it");
            return;
        };
        if let Some(source) = source_of(&kept.about, body) {
            self.sources.insert(kept.id.clone(), source);
        }
        self.workflows.push((kept.id, workflow));
    }

    fn file(&mut self, path: &str, text: Value) {
        self.has_rules |= path == blok_alerting::RULES_FILE;
        let Value::String(text) = text else { return };
        match path {
            "blok.json" => self.manifest = serde_json::from_str(&text).unwrap_or_default(),
            "blok.lock" => self.lock = serde_json::from_str(&text).unwrap_or_default(),
            _ => {
                let name = path.strip_prefix("dashboards/");
                if let Some(name) = name.and_then(|name| name.strip_suffix(".json")) {
                    self.dashboards.insert(name.to_owned(), text);
                }
            }
        }
    }

    /// What `blok.json` says under `key`, as far as this BLOK reads it.
    fn said<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        serde_json::from_value(self.manifest.get(key)?.clone()).ok()
    }

    /// The app's own name, which its metrics carry.
    pub(super) fn name(&self) -> Option<&str> {
        self.manifest["name"].as_str()
    }

    /// The names whose values no screen shows, besides the ones BLOK always hides.
    pub(super) fn hidden(&self) -> Vec<String> {
        let mut names: Vec<String> = self.said("redact").unwrap_or_default();
        names.extend(self.said::<Vec<String>>("neverStore").unwrap_or_default());
        names
    }

    pub(super) fn budgets(&self) -> BTreeMap<String, ConnectionBudget> {
        self.said("budgets").unwrap_or_default()
    }

    pub(super) fn ai(&self) -> AiConfig {
        self.said("ai").unwrap_or_default()
    }

    /// How the app keeps its connections; `None` when the release does not say.
    pub(super) fn connections(&self) -> Option<ProjectConnectionsConfig> {
        if self.manifest.get("connections").is_none() {
            return self.manifest.is_object().then(Default::default);
        }
        self.said("connections")
    }

    pub(super) fn keeps(&self) -> Keeps {
        let keeps = self.observability();
        Keeps {
            metrics: keeps.keeps_metrics(),
            logs: keeps.keeps_logs(),
        }
    }

    /// Whether BLOK evaluates the app's alerts, which are then in its database.
    pub(super) fn alerts(&self) -> bool {
        let own = self.observability();
        self.has_rules && own.has("alerting") && own.keeps_metrics()
    }

    fn observability(&self) -> ProjectObservabilityConfig {
        self.said("observability").unwrap_or_default()
    }

    /// How long the database has every run of the app, in ms.
    pub(super) fn every_run_for_ms(&self) -> i64 {
        let kept = super::retention::every_run_for(&self.manifest);
        i64::try_from(kept.as_millis()).unwrap_or(i64::MAX)
    }
}

/// The file a workflow was read from, when the release says it.
fn source_of(about: &Value, body: &mut Value) -> Option<WorkflowSource> {
    let text = body["text"].as_str().unwrap_or_default();
    Some(WorkflowSource {
        file: about["file"].as_str()?.to_owned(),
        language: match about["language"].as_str()? {
            "rust" => "rust",
            "typescript" => "typescript",
            _ => "json",
        },
        hash: super::migrate::checksum(text),
        lines: serde_json::from_value(body["lines"].take()).unwrap_or_default(),
        added: serde_json::from_value(body["added"].take()).unwrap_or_default(),
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use serde_json::json;

    use super::*;

    fn with(manifest: &str) -> Published {
        let mut published = Published::default();
        published.file("blok.json", json!(manifest));
        published
    }

    #[test]
    fn what_a_newer_app_says_hides_nothing_of_the_rest() {
        let app = with(
            r#"{ "name": "shop", "redact": ["cpf"], "neverStore": ["x-card"],
                "budgets": { "asaas": { "limit": 10, "per": "1h" } },
                "connections": { "store": "of-the-future" }, "somethingNew": 1 }"#,
        );
        assert_eq!(app.name(), Some("shop"));
        assert_eq!(app.hidden(), ["cpf", "x-card"]);
        assert_eq!(app.budgets().len(), 1);
        assert!(app.connections().is_none(), "it cannot say where they are");
        assert_eq!(app.keeps(), Keeps::default());
    }

    #[test]
    fn a_release_that_kept_no_text_says_nothing_of_connections() {
        let mut older = Published::default();
        older.file("blok.json", Value::Null);
        assert!(older.connections().is_none() && older.name().is_none());
        assert!(with("{}").connections().is_some());
        assert_eq!(older.every_run_for_ms(), 7 * 86_400_000);
        let short = with(r#"{ "retention": { "age": "90d", "traces": "3d" } }"#);
        assert_eq!(short.every_run_for_ms(), 3 * 86_400_000);
    }

    #[test]
    fn the_dashboards_go_by_the_name_of_their_file() {
        let mut app = with("{}");
        app.file("dashboards/sales.json", json!("{}"));
        app.file("queries/sales.sql", Value::Null);
        assert_eq!(app.dashboards.keys().collect::<Vec<_>>(), ["sales"]);
    }
}
