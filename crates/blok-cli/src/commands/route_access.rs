//! The access rule of the routes a block or recipe brings (ADR 0060).
//!
//! In a project with access rules a route that names none stops the whole app from loading. What
//! is about to be written is read first: without `--access <rule>` nothing is written, and with it
//! the app's copy of each such route names the rule, as an edit of the app's own (the block's
//! pristine copy stays, so `upgrade` keeps the rule).

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::Path;

use blok_domain::{AccessRule, BlokError, ErrorCategory};
use blok_registry::BlockFile;
use serde_json::{Value, json};

use crate::project::{cli_io, read_access_rules};

/// The routes of `files` that name no access rule while the project has some. Fails with
/// `access_rule_needed` when there are any and `rule` is `None`; `command` is what to run again.
pub(crate) fn routes_to_name(
    project_dir: &Path,
    files: &[BlockFile],
    rule: Option<&str>,
    command: &str,
) -> Result<Vec<String>, BlokError> {
    let rules = read_access_rules(project_dir)?;
    if let Some(rule) = rule
        && !rules.contains_key(rule)
    {
        return Err(BlokError::invalid_input(
            format!(
                "--access {rule}: blok.json \"access\" has no such rule ({}).",
                names(&rules)
            ),
            "cli.block",
        ));
    }
    if rules.is_empty() {
        return Ok(Vec::new());
    }
    let routes: Vec<String> = files
        .iter()
        .filter(|file| file.relative_path.starts_with("workflows/"))
        .filter(|file| serde_json::from_str(&file.content).is_ok_and(|wf| names_no_rule(&wf)))
        .map(|file| file.relative_path.clone())
        .collect();
    if rule.is_none() && !routes.is_empty() {
        return Err(needed(&routes, &rules, command));
    }
    Ok(routes)
}

/// Writes `rule` into the app's copy of each of `routes`; says so.
pub(crate) fn name_rule(
    project_dir: &Path,
    routes: &[String],
    rule: Option<&str>,
) -> Result<String, BlokError> {
    let Some(rule) = rule.filter(|_| !routes.is_empty()) else {
        return Ok(String::new());
    };
    for route in routes {
        let path = project_dir.join(route);
        let text =
            std::fs::read_to_string(&path).map_err(|e| cli_io(&format!("read {route}"), &e))?;
        let named = with_rule(&text, rule)?;
        std::fs::write(&path, named).map_err(|e| cli_io(&format!("write {route}"), &e))?;
    }
    let mut out = String::new();
    let _ = writeln!(
        out,
        "Access rule \"{rule}\" on {} route(s): {}. Change \"access\" in the ones that need another.",
        routes.len(),
        routes.join(", ")
    );
    Ok(out)
}

fn names(rules: &BTreeMap<String, AccessRule>) -> String {
    if rules.is_empty() {
        return "it has none".to_owned();
    }
    let names: Vec<&str> = rules.keys().map(String::as_str).collect();
    names.join(", ")
}

fn needed(routes: &[String], rules: &BTreeMap<String, AccessRule>, command: &str) -> BlokError {
    BlokError::new(
        "access_rule_needed",
        format!(
            "This project has access rules, and these routes name none: {}. Nothing was written.",
            routes.join(", ")
        ),
        "cli.block",
        ErrorCategory::Validation,
    )
    .with_remediation(format!(
        "Run `{command} --access <rule>` with one of blok.json's rules ({}).",
        names(rules)
    ))
}

/// The `http` and `mcp` triggers of a workflow that name no rule.
fn open_triggers(workflow: &Value) -> Vec<&'static str> {
    ["http", "mcp"]
        .into_iter()
        .filter(|kind| {
            let trigger = &workflow["trigger"][kind];
            trigger.is_object() && trigger["auth"]["access"].is_null()
        })
        .collect()
}

fn names_no_rule(workflow: &Value) -> bool {
    !open_triggers(workflow).is_empty()
}

/// `text` with the rule in each trigger that names none. The text is edited where the trigger is,
/// so the file keeps its layout; an edit counts only when it reads as exactly what was meant.
fn with_rule(text: &str, rule: &str) -> Result<String, BlokError> {
    let parse = |text: &str| {
        serde_json::from_str::<Value>(text)
            .map_err(|e| BlokError::unexpected(format!("A route's file: {e}"), "cli.block"))
    };
    let mut text = text.to_owned();
    for kind in open_triggers(&parse(&text)?) {
        let mut meant = parse(&text)?;
        let trigger = &mut meant["trigger"][kind];
        let (anchor, insert) = if trigger["auth"].is_object() {
            trigger["auth"]["access"] = json!(rule);
            ("auth", format!(" \"access\": {},", json!(rule)))
        } else {
            let auth = json!({ "mode": "public", "access": rule });
            trigger["auth"] = auth;
            let auth = format!("{{ \"mode\": \"public\", \"access\": {} }}", json!(rule));
            (kind, format!(" \"auth\": {auth},"))
        };
        text = inserted(&text, anchor, &insert, &meant)
            .map_or_else(|| serde_json::to_string_pretty(&meant), Ok)
            .map_err(|e| BlokError::unexpected(e.to_string(), "cli.block"))?;
    }
    Ok(text)
}

/// `insert` right after the `{` of the `"<anchor>": {` that makes the text read as `meant`.
fn inserted(text: &str, anchor: &str, insert: &str, meant: &Value) -> Option<String> {
    let key = format!("\"{anchor}\"");
    text.match_indices(&key).find_map(|(at, _)| {
        let after = at + key.len();
        let open = after + text[after..].find('{')? + 1;
        let edited = format!("{}{insert}{}", &text[..open], &text[open..]);
        serde_json::from_str::<Value>(&edited)
            .is_ok_and(|value| value == *meant)
            .then_some(edited)
    })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn the_rule_goes_where_the_trigger_is_and_the_layout_stays() {
        let text = "{\n  \"name\": \"auth\",\n  \"trigger\": {\n    \"http\": {\n      \"path\": \"/a\",\n      \"auth\": { \"mode\": \"required\" }\n    }\n  },\n  \"result\": { \"auth\": { \"mode\": \"x\" } }\n}\n";
        let edited = with_rule(text, "own").unwrap();
        assert_eq!(
            edited,
            text.replace(
                "{ \"mode\": \"required\"",
                "{ \"access\": \"own\", \"mode\": \"required\""
            )
        );
    }

    #[test]
    fn a_public_route_and_a_tool_get_an_auth_of_their_own() {
        let text = r#"{ "trigger": { "http": { "path": "/a" }, "mcp": { "description": "d" } } }"#;
        let edited: Value = serde_json::from_str(&with_rule(text, "own").unwrap()).unwrap();
        let auth = json!({ "mode": "public", "access": "own" });
        assert_eq!(edited["trigger"]["http"]["auth"], auth);
        assert_eq!(edited["trigger"]["mcp"]["auth"], auth);
        assert!(!names_no_rule(&edited));
    }

    #[test]
    fn a_workflow_no_one_calls_needs_no_rule() {
        assert!(!names_no_rule(
            &json!({ "trigger": { "cron": { "schedule": "* * * * *" } } })
        ));
        assert!(!names_no_rule(&json!({ "steps": [] })));
    }
}
