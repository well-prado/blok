//! The rule file, `alerts/rules.json` in an app: groups evaluated every `interval`, each rule a
//! `PromQL` expression, how long it must hold (`for`) and stay held after it stops
//! (`keepFiringFor`), its labels and annotations, and where it is delivered (`notify`).
//!
//! [`RuleFile`] is the file as written; [`RuleFile::compile`] checks every field (all problems at
//! once, each with its JSON path) and gives the [`RuleSet`] the evaluator runs.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use crate::duration::parse_duration_ms;
use crate::labels::{ALERTNAME, Labels, valid_label_name};
use crate::notify::{NotifyTarget, Via};
use crate::template::Template;

/// The workflow a notification starts unless its target names another.
pub const DEFAULT_NOTIFY_WORKFLOW: &str = "workflows/alerts/notify@1";
/// How often a group is evaluated unless it or the file's defaults say otherwise.
pub const DEFAULT_INTERVAL_MS: i64 = 60_000;
/// How often a firing alert is notified again (Alertmanager's `repeat_interval`).
pub const DEFAULT_REPEAT_INTERVAL_MS: i64 = 4 * 3_600_000;
/// The severities a rule may name; the value becomes its `severity` label.
pub const SEVERITIES: &[&str] = &["critical", "warning", "info"];

/// `alerts/rules.json` as written.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuleFile {
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    #[serde(default, skip_serializing_if = "Defaults::is_empty")]
    pub defaults: Defaults,
    #[serde(default)]
    pub groups: Vec<RuleGroup>,
}

/// What every group and rule takes unless it says otherwise.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Defaults {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_interval: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notify: Vec<NotifyTarget>,
    /// Labels every alert gets, readable as `{{ $externalLabels.<name> }}` (`app`, `env`).
    #[serde(default, skip_serializing_if = "Labels::is_empty")]
    pub external_labels: Labels,
}

impl Defaults {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// A group: its rules are evaluated one after the other at the same instant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RuleGroup {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<Vec<NotifyTarget>>,
    pub rules: Vec<Rule>,
}

/// One alerting rule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Rule {
    #[serde(alias = "name")]
    pub alert: String,
    pub expr: String,
    #[serde(rename = "for", default, skip_serializing_if = "Option::is_none")]
    pub for_: Option<String>,
    #[serde(
        alias = "keep_firing_for",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub keep_firing_for: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub severity: Option<String>,
    #[serde(default, skip_serializing_if = "Labels::is_empty")]
    pub labels: Labels,
    #[serde(default, skip_serializing_if = "Labels::is_empty")]
    pub annotations: Labels,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_interval: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notify: Option<Vec<NotifyTarget>>,
}

/// One problem in a rule file, at a JSON path (`groups[0].rules[2].for`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleError {
    pub path: String,
    pub message: String,
}

impl std::fmt::Display for RuleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

/// The checked rules, ready to evaluate.
#[derive(Debug, Clone, Default)]
pub struct RuleSet {
    pub groups: Vec<CompiledGroup>,
    pub external_labels: Labels,
}

#[derive(Debug, Clone)]
pub struct CompiledGroup {
    pub name: String,
    pub interval_ms: i64,
    pub rules: Vec<CompiledRule>,
}

#[derive(Debug, Clone)]
pub struct CompiledRule {
    /// `<group>/<alert>`: the key of the rule's alerts in the store.
    pub key: String,
    pub group: String,
    pub alert: String,
    pub expr: String,
    pub for_ms: i64,
    pub keep_firing_for_ms: i64,
    pub repeat_interval_ms: i64,
    /// Label templates (the severity included), rendered per alert.
    pub labels: Vec<(String, Template)>,
    pub annotations: Vec<(String, Template)>,
    /// Each target with its workflow resolved.
    pub notify: Vec<NotifyTarget>,
}

impl RuleFile {
    /// Parses the file's JSON.
    pub fn parse(text: &str) -> Result<Self, Vec<RuleError>> {
        serde_json::from_str(text).map_err(|e| {
            vec![RuleError {
                path: format!("line {} column {}", e.line(), e.column()),
                message: e.to_string(),
            }]
        })
    }

    /// Checks every field and gives the rules to evaluate, or every problem found.
    pub fn compile(&self) -> Result<RuleSet, Vec<RuleError>> {
        let mut errors = Vec::new();
        let defaults = CompileDefaults::of(&self.defaults, &mut errors);
        let mut seen = BTreeSet::new();
        let mut groups = Vec::new();
        for (gi, group) in self.groups.iter().enumerate() {
            let path = format!("groups[{gi}]");
            if group.name.trim().is_empty() {
                push(&mut errors, &format!("{path}.name"), "a group needs a name");
            } else if !seen.insert(group.name.clone()) {
                push(
                    &mut errors,
                    &format!("{path}.name"),
                    "two groups share this name",
                );
            }
            groups.push(compile_group(group, &path, &defaults, &mut errors));
        }
        for name in self.defaults.external_labels.keys() {
            if !valid_label_name(name) {
                push(
                    &mut errors,
                    "defaults.externalLabels",
                    &format!("\"{name}\" is not a label name"),
                );
            }
        }
        if errors.is_empty() {
            Ok(RuleSet {
                groups,
                external_labels: self.defaults.external_labels.clone(),
            })
        } else {
            Err(errors)
        }
    }
}

/// Parses and compiles `alerts/rules.json` in one step.
pub fn load_rules(text: &str) -> Result<RuleSet, Vec<RuleError>> {
    RuleFile::parse(text)?.compile()
}

struct CompileDefaults<'a> {
    interval_ms: i64,
    repeat_interval_ms: i64,
    workflow: String,
    notify: &'a [NotifyTarget],
}

impl<'a> CompileDefaults<'a> {
    fn of(defaults: &'a Defaults, errors: &mut Vec<RuleError>) -> Self {
        Self {
            interval_ms: duration(
                defaults.interval.as_deref(),
                "defaults.interval",
                DEFAULT_INTERVAL_MS,
                true,
                errors,
            ),
            repeat_interval_ms: duration(
                defaults.repeat_interval.as_deref(),
                "defaults.repeatInterval",
                DEFAULT_REPEAT_INTERVAL_MS,
                true,
                errors,
            ),
            workflow: defaults
                .workflow
                .clone()
                .unwrap_or_else(|| DEFAULT_NOTIFY_WORKFLOW.to_owned()),
            notify: &defaults.notify,
        }
    }
}

fn compile_group(
    group: &RuleGroup,
    path: &str,
    defaults: &CompileDefaults<'_>,
    errors: &mut Vec<RuleError>,
) -> CompiledGroup {
    let interval_ms = duration(
        group.interval.as_deref(),
        &format!("{path}.interval"),
        defaults.interval_ms,
        true,
        errors,
    );
    let notify = group.notify.as_deref().unwrap_or(defaults.notify);
    let mut seen = BTreeSet::new();
    let mut rules = Vec::new();
    for (ri, rule) in group.rules.iter().enumerate() {
        let rpath = format!("{path}.rules[{ri}]");
        if !seen.insert(rule.alert.clone()) {
            push(
                errors,
                &format!("{rpath}.alert"),
                "two rules of this group share this name",
            );
        }
        let notify = rule.notify.as_deref().unwrap_or(notify);
        rules.push(compile_rule(
            rule,
            &group.name,
            &rpath,
            defaults,
            notify,
            errors,
        ));
    }
    if group.rules.is_empty() {
        push(
            errors,
            &format!("{path}.rules"),
            "a group needs at least one rule",
        );
    }
    CompiledGroup {
        name: group.name.clone(),
        interval_ms,
        rules,
    }
}

fn compile_rule(
    rule: &Rule,
    group: &str,
    path: &str,
    defaults: &CompileDefaults<'_>,
    notify: &[NotifyTarget],
    errors: &mut Vec<RuleError>,
) -> CompiledRule {
    if !valid_label_name(&rule.alert) {
        push(
            errors,
            &format!("{path}.alert"),
            "an alert name is a label value of [a-zA-Z_][a-zA-Z0-9_]*",
        );
    }
    if rule.expr.trim().is_empty() {
        push(
            errors,
            &format!("{path}.expr"),
            "a rule needs an expression",
        );
    }
    let for_ms = duration(
        rule.for_.as_deref(),
        &format!("{path}.for"),
        0,
        false,
        errors,
    );
    let keep_firing_for_ms = duration(
        rule.keep_firing_for.as_deref(),
        &format!("{path}.keepFiringFor"),
        0,
        false,
        errors,
    );
    let repeat_interval_ms = duration(
        rule.repeat_interval.as_deref(),
        &format!("{path}.repeatInterval"),
        defaults.repeat_interval_ms,
        true,
        errors,
    );
    let labels = rule_labels(rule, path, errors);
    let annotations = templates(
        &rule.annotations,
        &format!("{path}.annotations"),
        false,
        errors,
    );
    let notify = notify
        .iter()
        .enumerate()
        .filter_map(|(i, target)| {
            target
                .resolve(&defaults.workflow)
                .map_err(|m| push(errors, &format!("{path}.notify[{i}]"), &m))
                .ok()
        })
        .collect();
    CompiledRule {
        key: format!("{group}/{}", rule.alert),
        group: group.to_owned(),
        alert: rule.alert.clone(),
        expr: rule.expr.clone(),
        for_ms,
        keep_firing_for_ms,
        repeat_interval_ms,
        labels,
        annotations,
        notify,
    }
}

/// The rule's label templates with `severity` from its field, checked.
fn rule_labels(rule: &Rule, path: &str, errors: &mut Vec<RuleError>) -> Vec<(String, Template)> {
    let mut labels = rule.labels.clone();
    if let Some(severity) = &rule.severity {
        if !SEVERITIES.contains(&severity.as_str()) {
            push(
                errors,
                &format!("{path}.severity"),
                &format!("\"{severity}\" is not one of {}", SEVERITIES.join(", ")),
            );
        }
        if let Some(other) = labels.get("severity").filter(|s| *s != severity) {
            push(
                errors,
                &format!("{path}.labels.severity"),
                &format!("\"{other}\" differs from the rule's severity \"{severity}\""),
            );
        }
        labels.insert("severity".to_owned(), severity.clone());
    }
    if labels.contains_key(ALERTNAME) {
        push(
            errors,
            &format!("{path}.labels.{ALERTNAME}"),
            "the alert name is the rule's own",
        );
    }
    templates(&labels, &format!("{path}.labels"), true, errors)
}

fn templates(
    map: &Labels,
    path: &str,
    names_are_labels: bool,
    errors: &mut Vec<RuleError>,
) -> Vec<(String, Template)> {
    let mut out = Vec::new();
    for (name, text) in map {
        if names_are_labels && !valid_label_name(name) {
            push(errors, &format!("{path}.{name}"), "not a label name");
            continue;
        }
        match Template::parse(text) {
            Ok(template) => out.push((name.clone(), template)),
            Err(message) => push(errors, &format!("{path}.{name}"), &message),
        }
    }
    out
}

/// A duration field: `fallback` when absent; refused when it does not parse, or is zero where
/// zero makes no sense (`positive`).
fn duration(
    text: Option<&str>,
    path: &str,
    fallback: i64,
    positive: bool,
    errors: &mut Vec<RuleError>,
) -> i64 {
    let Some(text) = text else {
        return fallback;
    };
    match parse_duration_ms(text) {
        Some(ms) if positive && ms == 0 => {
            push(errors, path, "must be longer than zero");
            fallback
        }
        Some(ms) => ms,
        None => {
            push(
                errors,
                path,
                &format!("\"{text}\" is not a duration (30s, 5m, 1h30m)"),
            );
            fallback
        }
    }
}

fn push(errors: &mut Vec<RuleError>, path: &str, message: &str) {
    errors.push(RuleError {
        path: path.to_owned(),
        message: message.to_owned(),
    });
}

/// The problems as one `invalid_input` error, each in `details.errors`.
pub fn rule_errors_to_blok(file: &str, errors: &[RuleError]) -> blok_domain::BlokError {
    let lines: Vec<String> = errors.iter().map(ToString::to_string).collect();
    blok_domain::BlokError::invalid_input(
        format!(
            "{file} has {} problem(s): {}",
            errors.len(),
            lines.join("; ")
        ),
        "alerting.rules",
    )
    .with_details(serde_json::json!({ "file": file, "errors": lines }))
}

impl Via {
    /// The block a delivery goes through.
    pub fn block(self) -> &'static str {
        match self {
            Self::Mail => "@blok/mail",
            Self::Notifications => "@blok/notifications",
            Self::Webhooks => "@blok/webhooks",
        }
    }
}
