//! What is wrong with the files Studio draws and the alert loop reads: `dashboards/*.json` and
//! `alerts/rules.json` (BLOK-450). Neither stops an app, so `blokctl check` warns; Studio refuses to
//! save one that is wrong.

use std::path::Path;

use blok_domain::{JsonSchema, validate_and_apply_defaults};
use serde_json::Value;

const RULES: &str = "alerts/rules.json";

/// What is wrong with the text of the project's `file`; `None` too for a file of another kind.
pub(crate) fn wrong(file: &str, text: &str) -> Option<String> {
    if file == RULES {
        return rules(text).err();
    }
    let name = file.strip_prefix("dashboards/")?.strip_suffix(".json")?;
    if name.contains('/') {
        return None;
    }
    dashboard(text).err()
}

fn rules(text: &str) -> Result<(), String> {
    let set = blok_alerting::load_rules(text).map_err(|errors| {
        let errors: Vec<String> = errors.iter().map(ToString::to_string).collect();
        errors.join("; ")
    })?;
    for rule in set.groups.iter().flat_map(|group| &group.rules) {
        blok_promql::parse(&rule.expr).map_err(|e| format!("{}: {e}", rule.alert))?;
    }
    Ok(())
}

fn dashboard(text: &str) -> Result<(), String> {
    let found: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let schema: JsonSchema =
        serde_json::from_value(blok_domain::schemas::dashboard_v1()).map_err(|e| e.to_string())?;
    validate_and_apply_defaults(&schema, found).map(drop)
}

/// What is wrong in the project, a line for each file.
pub(crate) fn all(project_dir: &Path) -> Vec<String> {
    let folder = std::fs::read_dir(project_dir.join("dashboards"));
    let entries = folder.into_iter().flatten().flatten();
    let names = entries.map(|entry| format!("dashboards/{}", entry.file_name().to_string_lossy()));
    let mut files: Vec<String> = names.chain([RULES.to_owned()]).collect();
    files.sort();
    let line = |file: String| {
        let text = std::fs::read_to_string(project_dir.join(&file)).ok()?;
        Some(format!("{file}: {}", wrong(&file, &text)?))
    };
    files.into_iter().filter_map(line).collect()
}

#[cfg(test)]
mod tests {
    use super::wrong;

    #[test]
    fn a_dashboard_and_a_rule_say_what_is_wrong() {
        assert_eq!(
            wrong("dashboards/a.json", r#"{ "title": "A", "panels": [] }"#),
            None
        );
        let why = wrong("dashboards/a.json", r#"{ "title": "A" }"#).unwrap_or_default();
        assert!(why.contains("panels"), "{why}");
        let why = wrong(
            "alerts/rules.json",
            r#"{ "groups": [{ "name": "a", "rules": [{ "alert": "A", "expr": "((" }] }] }"#,
        );
        assert!(why.is_some());
        assert_eq!(wrong("workflows/a.json", "no"), None);
    }
}
