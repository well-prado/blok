//! Access rules (ADR 0060): blok.json `access` names who may use what, once, and an http route or
//! an MCP tool picks one by name in `auth.access`. [`apply_access`] turns the name into the
//! workflow's first step, so everything after it (the checker, the journal, traces, the errors'
//! statuses) sees an ordinary step.
//!
//! It fails closed: in a project with rules, a route that names none does not load, and a name
//! nothing resolved is a problem for the checker, so no engine is built with it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::contract::AuthPolicy;
use crate::error::CODE_FORBIDDEN;
use crate::ir::{Entry, FailEntry, OrderedInputs, Step, Workflow};

/// The step a rule becomes: what the rule's node returned reads as `${access.<field>}`.
pub const ACCESS_STEP: &str = "access";

/// One rule of blok.json `access`: a node that fails unless the caller may go on (or, with `allow`,
/// whose answer decides), or `open`, the reason a route that names it needs no check here.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccessRule {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    #[serde(default, skip_serializing_if = "OrderedInputs::is_empty")]
    pub inputs: OrderedInputs,
    /// The condition over the node's answer that lets the caller in
    /// (`${access.rows.0.admin} == true`); anything else fails with `forbidden`. Without it, a node
    /// that answers lets the caller in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<String>,
}

impl AccessRule {
    /// The step the rule puts first in a workflow: `None` for an `open` rule. Fails on a rule
    /// that is neither a node nor a reason, or both.
    pub fn step(&self) -> Result<Option<Step>, &'static str> {
        match (&self.node, self.open.as_deref().map(str::trim)) {
            (Some(node), None) => Ok(Some(Step {
                name: ACCESS_STEP.to_owned(),
                node: node.clone(),
                inputs: self.inputs.clone(),
                connect: BTreeMap::new(),
                sealed: BTreeMap::new(),
                stream: None,
                condition: None,
                each: None,
                concurrency: None,
                until: None,
                retries: None,
                deadline: None,
                off: false,
                never_store: false,
                on_error: None,
                catch: None,
                undo: None,
                output: None,
            })),
            (None, Some(reason))
                if !reason.is_empty() && self.inputs.is_empty() && self.allow.is_none() =>
            {
                Ok(None)
            }
            _ => Err(
                "needs either a \"node\" (with its \"inputs\" and \"allow\") or \"open\", the reason its routes need no check",
            ),
        }
    }

    /// The entry after the step: the refusal of a caller `allow` does not let in.
    fn refusal(&self, name: &str) -> Option<Entry> {
        let allow = self.allow.as_ref()?;
        Some(Entry::Fail(FailEntry {
            fail: CODE_FORBIDDEN.to_owned(),
            message: Some(format!(
                "The access rule \"{name}\" does not let you do this."
            )),
            field: None,
            condition: Some(format!("!({allow})")),
        }))
    }
}

/// The step an access rule became: the workflow's first.
#[must_use]
pub fn access_step(workflow: &Workflow) -> Option<&Step> {
    match workflow.steps.first() {
        Some(Entry::Step(step)) if step.name == ACCESS_STEP && step.condition.is_none() => {
            Some(step)
        }
        _ => None,
    }
}

/// Takes the access rule each trigger of `workflow` names and puts it first in its steps. With
/// any rule in the project, every http route and MCP tool has to name one.
pub fn apply_access(
    workflow: &mut Workflow,
    rules: &BTreeMap<String, AccessRule>,
) -> Result<(), String> {
    let Some(trigger) = workflow.trigger.as_mut() else {
        return Ok(());
    };
    let take = |auth: Option<&mut AuthPolicy>| auth.and_then(|a| a.access.take());
    let http = trigger.http.as_mut().map(|t| take(t.auth.as_mut()));
    let mcp = trigger.mcp.as_mut().map(|t| take(t.auth.as_mut()));
    let callerless = trigger.cron.is_some()
        || trigger.queue.is_some()
        || trigger.stream.is_some()
        || trigger.channel.is_some()
        || trigger.runs.is_some()
        || trigger.release.is_some();
    let mut named: Option<String> = None;
    for (kind, name) in [("http", http), ("mcp", mcp)] {
        match name {
            None => {}
            Some(None) if rules.is_empty() => {}
            Some(None) => return Err(unnamed(kind, rules)),
            Some(Some(name)) => {
                if let Some(other) = named.as_ref().filter(|other| **other != name) {
                    return Err(format!(
                        "its http and mcp triggers name two access rules (\"{other}\", \"{name}\"). They run the same steps, so name one."
                    ));
                }
                named = Some(name);
            }
        }
    }
    let Some(name) = named else {
        return Ok(());
    };
    let Some(rule) = rules.get(&name) else {
        return Err(format!(
            "auth.access \"{name}\" is not a rule of blok.json \"access\" ({}).",
            known(rules)
        ));
    };
    let step = rule
        .step()
        .map_err(|why| format!("blok.json access \"{name}\" {why}."))?;
    if let Some(step) = step {
        if callerless {
            return Err(format!(
                "auth.access \"{name}\" checks a caller, and its cron, queue or stream trigger has none. Give that trigger a workflow of its own."
            ));
        }
        let refusal = rule.refusal(&name);
        if refusal.is_some()
            && let Some(http) = trigger.http.as_mut()
        {
            http.errors.entry(CODE_FORBIDDEN.to_owned()).or_insert(403);
        }
        let first = std::iter::once(Entry::Step(step)).chain(refusal);
        workflow.steps.splice(0..0, first);
    }
    Ok(())
}

fn unnamed(kind: &str, rules: &BTreeMap<String, AccessRule>) -> String {
    format!(
        "its {kind} trigger names no access rule. This project has access rules, so each route says which one it follows: \"auth\": {{ \"mode\": \"required\", \"access\": \"<rule>\" }}, one of {}.",
        known(rules)
    )
}

fn known(rules: &BTreeMap<String, AccessRule>) -> String {
    if rules.is_empty() {
        return "it has none".to_owned();
    }
    let names: Vec<&str> = rules.keys().map(String::as_str).collect();
    names.join(", ")
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    fn rules() -> BTreeMap<String, AccessRule> {
        serde_json::from_value(json!({
            "member": { "node": "teams/member@1", "inputs": { "user": "${auth.subject}" } },
            "own": { "open": "Reads only the caller's own rows." }
        }))
        .unwrap()
    }

    fn workflow(trigger: &Value) -> Workflow {
        serde_json::from_value(json!({
            "name": "orders/list", "trigger": trigger,
            "steps": [{ "name": "run", "node": "data/map@1" }]
        }))
        .unwrap()
    }

    fn http(auth: &Value) -> Workflow {
        workflow(&json!({ "http": { "method": "GET", "path": "/orders", "auth": auth } }))
    }

    fn step_names(wf: &Workflow) -> Vec<&str> {
        wf.steps
            .iter()
            .filter_map(|e| match e {
                Entry::Step(step) => Some(step.name.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_named_rule_is_the_first_step_and_leaves_no_name_behind() {
        let mut wf = http(&json!({ "mode": "required", "access": "member" }));
        apply_access(&mut wf, &rules()).unwrap();
        assert_eq!(step_names(&wf), ["access", "run"]);
        let mut by_hand = http(&json!({ "mode": "required" }));
        by_hand.steps.insert(
            0,
            serde_json::from_value(json!({
                "name": "access", "node": "teams/member@1", "inputs": { "user": "${auth.subject}" }
            }))
            .unwrap(),
        );
        assert_eq!(wf, by_hand);
    }

    #[test]
    fn a_rule_with_allow_refuses_what_its_condition_does_not_let_in() {
        let mut rules = rules();
        let member = rules.get_mut("member").unwrap();
        member.allow = Some("${access.role} == \"admin\"".to_owned());
        let mut wf = http(&json!({ "mode": "required", "access": "member" }));
        apply_access(&mut wf, &rules).unwrap();
        let steps = serde_json::to_value(&wf.steps).unwrap();
        assert_eq!(steps[1]["fail"], "forbidden");
        assert_eq!(steps[1]["if"], "!(${access.role} == \"admin\")");
        assert_eq!(steps[2]["name"], "run");
        let errors = &wf.trigger.unwrap().http.unwrap().errors;
        assert_eq!(errors["forbidden"], 403);
    }

    #[test]
    fn an_open_rule_adds_no_step() {
        let mut wf = http(&json!({ "mode": "required", "access": "own" }));
        apply_access(&mut wf, &rules()).unwrap();
        assert_eq!(step_names(&wf), ["run"]);
    }

    #[test]
    fn a_route_without_a_rule_is_refused_once_the_project_has_rules() {
        let tool = json!({ "mcp": { "tool": "list" } });
        let public = json!({ "http": { "method": "GET", "path": "/orders" } });
        let signed_in = json!({ "http": { "method": "GET", "path": "/orders", "auth": { "mode": "required" } } });
        for trigger in [&tool, &public, &signed_in] {
            let why = apply_access(&mut workflow(trigger), &rules()).unwrap_err();
            assert!(why.contains("names no access rule"), "{why}");
            assert!(why.contains("member, own"), "{why}");
            apply_access(&mut workflow(trigger), &BTreeMap::new()).unwrap();
        }
        // One trigger's rule does not cover the other.
        let both = json!({
            "http": { "method": "GET", "path": "/orders", "auth": { "access": "own" } },
            "mcp": { "tool": "list" }
        });
        let why = apply_access(&mut workflow(&both), &rules()).unwrap_err();
        assert!(why.contains("its mcp trigger"), "{why}");
        // What no caller starts has nothing to name.
        apply_access(
            &mut workflow(&json!({ "queue": { "name": "q" } })),
            &rules(),
        )
        .unwrap();
    }

    #[test]
    fn a_rule_that_cannot_run_is_refused() {
        let named = |name: &str| json!({ "mode": "required", "access": name });
        let refused = |mut wf: Workflow, rules: &BTreeMap<String, AccessRule>| {
            apply_access(&mut wf, rules).unwrap_err()
        };
        assert!(refused(http(&named("admin")), &rules()).contains("is not a rule"));
        assert!(refused(http(&named("member")), &BTreeMap::new()).contains("is not a rule"));
        for broken in [
            json!({}),
            json!({ "open": "  " }),
            json!({ "node": "teams/member@1", "open": "why" }),
            json!({ "inputs": { "user": "x" }, "open": "why" }),
            json!({ "allow": "${access.ok} == true", "open": "why" }),
        ] {
            let rules =
                BTreeMap::from([("broken".to_owned(), serde_json::from_value(broken).unwrap())]);
            assert!(refused(http(&named("broken")), &rules).contains("needs either"));
        }
        let two = json!({
            "http": { "method": "GET", "path": "/orders", "auth": named("own") },
            "mcp": { "auth": named("member") }
        });
        assert!(refused(workflow(&two), &rules()).contains("two access rules"));
        let cron = json!({
            "http": { "method": "GET", "path": "/orders", "auth": named("member") },
            "cron": { "schedule": "@daily" }
        });
        assert!(refused(workflow(&cron), &rules()).contains("has none"));
    }
}
