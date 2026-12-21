#![allow(unknown_lints, clippy::assert_is_empty)]
//! `alerts/rules.json`: what it accepts, every problem it reports at once, and its schema.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cognitive_complexity,
    clippy::too_many_lines
)]

use blok_alerting::{
    DEFAULT_NOTIFY_WORKFLOW, RULES_SCHEMA_NAME, RuleFile, Via, load_rules, rule_errors_to_blok,
    rules_schema_v1,
};

#[test]
fn a_full_rule_file_compiles_with_defaults_applied() {
    let text = r#"{
      "$schema": "https://raw.githubusercontent.com/well-prado/blok/main/schemas/v1/alert-rules.schema.json",
      "defaults": { "interval": "30s", "repeatInterval": "1h",
        "notify": [{ "via": "mail", "to": "oncall@example.com" }],
        "externalLabels": { "app": "shop" } },
      "groups": [
        { "name": "runs", "rules": [
          { "alert": "BlokWorkflowErrorRate", "expr": "rate(x[5m]) > 0.02", "for": "5m",
            "keepFiringFor": "1m", "severity": "critical",
            "annotations": { "summary": "{{ $labels.workflow }}: {{ $value | humanizePercentage }}" } } ] },
        { "name": "ops", "interval": "1m",
          "notify": [{ "via": "webhooks", "url": "https://hooks.example.com/a", "sendResolved": false },
                     { "via": "notifications", "to": "usr_1", "channels": ["in_app"], "workflow": "workflows/ops/page@2" }],
          "rules": [{ "name": "Down", "expr": "up == 0" }] } ] }"#;
    let set = load_rules(text).unwrap();
    assert_eq!(set.external_labels["app"], "shop");
    let runs = &set.groups[0];
    assert_eq!(runs.interval_ms, 30_000);
    let rule = &runs.rules[0];
    assert_eq!(rule.key, "runs/BlokWorkflowErrorRate");
    assert_eq!((rule.for_ms, rule.keep_firing_for_ms), (300_000, 60_000));
    assert_eq!(rule.repeat_interval_ms, 3_600_000);
    assert_eq!(rule.notify[0].via, Via::Mail);
    assert_eq!(rule.notify[0].workflow_id(), DEFAULT_NOTIFY_WORKFLOW);
    let ops = &set.groups[1].rules[0];
    assert_eq!(ops.alert, "Down", "`name` is accepted for `alert`");
    assert_eq!(ops.notify.len(), 2);
    assert!(!ops.notify[0].sends_resolved());
    assert_eq!(ops.notify[1].workflow_id(), "workflows/ops/page@2");
}

#[test]
fn every_problem_is_reported_with_its_path() {
    let text = r#"{ "groups": [
      { "name": "g", "interval": "0s", "rules": [
        { "alert": "bad name", "expr": " ", "for": "5 minutes", "severity": "page",
          "labels": { "alertname": "x", "bad-label": "y" },
          "annotations": { "summary": "{{ $labels.x | shout }}", "d": "{{ .Foo }}", "e": "{{ $value" },
          "notify": [{ "via": "mail", "to": "nobody" }, { "via": "webhooks", "url": "ftp://x" },
                     { "via": "notifications" }, { "via": "mail", "to": "a@b", "channels": ["in_app"] },
                     { "via": "notifications", "to": "u", "channels": ["fax"] },
                     { "via": "mail", "to": "a@b", "workflow": "notify" }] },
        { "alert": "A", "expr": "x", "keepFiringFor": "forever" },
        { "alert": "A", "expr": "y" } ] },
      { "name": "g", "rules": [] } ] }"#;
    let errors = RuleFile::parse(text).unwrap().compile().unwrap_err();
    let paths: Vec<&str> = errors.iter().map(|e| e.path.as_str()).collect();
    for want in [
        "groups[0].interval",
        "groups[0].rules[0].alert",
        "groups[0].rules[0].expr",
        "groups[0].rules[0].for",
        "groups[0].rules[0].severity",
        "groups[0].rules[0].labels.alertname",
        "groups[0].rules[0].labels.bad-label",
        "groups[0].rules[0].annotations.summary",
        "groups[0].rules[0].annotations.d",
        "groups[0].rules[0].annotations.e",
        "groups[0].rules[0].notify[0]",
        "groups[0].rules[0].notify[1]",
        "groups[0].rules[0].notify[2]",
        "groups[0].rules[0].notify[3]",
        "groups[0].rules[0].notify[4]",
        "groups[0].rules[0].notify[5]",
        "groups[0].rules[1].keepFiringFor",
        "groups[0].rules[2].alert",
        "groups[1].name",
        "groups[1].rules",
    ] {
        assert!(paths.contains(&want), "{want} missing from {paths:?}");
    }
    let err = rule_errors_to_blok("alerts/rules.json", &errors);
    assert_eq!(err.code, "invalid_input");
    assert!(
        err.message.starts_with("alerts/rules.json has "),
        "{}",
        err.message
    );
}

#[test]
fn unknown_fields_and_bad_json_are_refused() {
    let errors = load_rules(r#"{ "groups": [], "evaluation_interval": "1m" }"#).unwrap_err();
    assert!(errors[0].message.contains("unknown field"), "{errors:?}");
    let errors = load_rules("{ not json").unwrap_err();
    assert!(errors[0].path.starts_with("line 1"), "{errors:?}");
    let errors = load_rules(r#"{ "groups": [{ "name": "g", "rules": [{ "alert": "A", "expr": "x", "notify": [{ "via": "sms" }] }] }] }"#)
        .unwrap_err();
    assert!(errors[0].message.contains("unknown variant"), "{errors:?}");
}

#[test]
fn the_published_schema_is_the_one_the_crate_makes() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../schemas/v1")
        .join(format!("{RULES_SCHEMA_NAME}.schema.json"));
    let made = format!(
        "{}\n",
        serde_json::to_string_pretty(&rules_schema_v1()).unwrap()
    );
    if std::env::var_os("BLOK_UPDATE_SCHEMAS").is_some() {
        std::fs::write(&path, &made).unwrap();
    }
    let published = std::fs::read_to_string(&path).unwrap_or_default();
    assert_eq!(
        published, made,
        "schemas/v1/alert-rules.schema.json is stale: run BLOK_UPDATE_SCHEMAS=1 cargo test -p blok-alerting --test rules_file"
    );
}
