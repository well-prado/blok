//! `blokctl obs add alerting --backend blok` (CLOUD-16): alerts/rules.json with the overview
//! rules BLOK evaluates, workflows/alerts/notify@1 wired to the mail, notifications and webhooks
//! blocks (ejected when missing), no Prometheus rules, and an app that `blokctl check` passes.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines
)]

use std::path::{Path, PathBuf};

use blok_cli::{Cli, execute_cli};
use blok_domain::{BlokError, HostOs};
use blok_engine::FakeBinaryProbe;
use clap::Parser;
use serde_json::Value;

fn fresh_dir(label: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("blok-obs-alerting-{label}-{nanos}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

async fn run(dir: &Path, args: &[&str]) -> Result<String, BlokError> {
    let probe = FakeBinaryProbe::new(HostOs::MacOs).with_binary("node", "22.0.0");
    let mut full = vec!["blokctl"];
    full.extend_from_slice(args);
    execute_cli(Cli::parse_from(full), dir, &probe).await
}

async fn new_app(label: &str) -> PathBuf {
    let base = fresh_dir(label);
    run(&base, &["init", "shop", "--runtimes", "runtime.nodejs"])
        .await
        .unwrap();
    base.join("shop")
}

fn read_json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn steps(workflow: &Value) -> Vec<(String, String)> {
    workflow["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["node"].as_str().unwrap().to_owned(),
                s["if"].as_str().unwrap().to_owned(),
            )
        })
        .collect()
}

#[tokio::test]
async fn backend_blok_scaffolds_rules_and_a_notify_workflow_that_checks() {
    let dir = new_app("targets").await;
    let out = run(
        &dir,
        &[
            "obs",
            "add",
            "alerting",
            "--backend",
            "blok",
            "--notify",
            "mail:oncall@example.com",
            "--notify",
            "webhooks:https://hooks.example.com/blok",
        ],
    )
    .await
    .unwrap();
    assert!(out.contains("alerts/rules.json"), "{out}");
    assert!(out.contains("workflows/alerts/notify@1"), "{out}");

    let text = std::fs::read_to_string(dir.join("alerts/rules.json")).unwrap();
    let rules = blok_alerting::load_rules(&text).unwrap();
    let names: Vec<&str> = rules
        .groups
        .iter()
        .flat_map(|g| g.rules.iter().map(|r| r.alert.as_str()))
        .collect();
    assert_eq!(names.len(), 15, "{names:?}");
    assert!(names.contains(&"BlokJournalDown") && names.contains(&"BlokOtlpSpansLost"));
    let target_down = rules.groups[2].rules[0].expr.clone();
    assert_eq!(target_down, "up{job=\"shop\"} == 0");
    assert_eq!(rules.external_labels["app"], "shop");
    let journal = &rules.groups[1].rules[0];
    assert_eq!((journal.for_ms, journal.notify.len()), (60_000, 2));
    let rules_json = read_json(&dir.join("alerts/rules.json"));
    assert!(
        rules_json["$schema"]
            .as_str()
            .unwrap()
            .ends_with("/schemas/v1/alert-rules.schema.json")
    );

    let notify = read_json(&dir.join("workflows/v1/alerts/notify/notify.json"));
    assert_eq!(
        steps(&notify),
        [
            (
                "mail/send-template@1".to_owned(),
                "${request.body.via} == 'mail'".to_owned()
            ),
            (
                "webhooks/deliver@1".to_owned(),
                "${request.body.via} == 'webhooks'".to_owned()
            ),
        ]
    );
    assert!(
        notify.get("trigger").is_none(),
        "started by serve, not a route"
    );
    assert!(dir.join("blocks/mail.block.json").is_file());
    assert!(dir.join("blocks/webhooks.block.json").is_file());
    assert!(!dir.join("blocks/notifications.block.json").exists());
    assert!(
        !dir.join("observability/alerts/blok-alerts.yml").exists(),
        "no Prometheus rules with --backend blok"
    );
    let blok_json = read_json(&dir.join("blok.json"));
    let modules = blok_json["observability"]["modules"].to_string();
    assert!(
        modules.contains("alerting") && modules.contains("metrics"),
        "{modules}"
    );

    let check = run(&dir, &["check"]).await;
    assert!(check.is_ok(), "check: {check:?}");

    // Another module later keeps BLOK rules: no Prometheus file appears, rules.json is kept.
    std::fs::write(dir.join("alerts/rules.json"), &text).unwrap();
    run(&dir, &["obs", "add", "dashboards"]).await.unwrap();
    assert!(!dir.join("observability/alerts/blok-alerts.yml").exists());
}

#[tokio::test]
async fn without_targets_every_block_is_wired_and_the_app_checks() {
    let dir = new_app("all").await;
    let out = run(&dir, &["obs", "add", "alerting", "--backend", "blok"])
        .await
        .unwrap();
    assert!(out.contains("No --notify target"), "{out}");
    let notify = read_json(&dir.join("workflows/v1/alerts/notify/notify.json"));
    let nodes: Vec<String> = steps(&notify).into_iter().map(|(n, _)| n).collect();
    assert_eq!(
        nodes,
        [
            "mail/send-template@1",
            "workflows/notifications/notify@1",
            "webhooks/deliver@1"
        ]
    );
    for block in ["mail", "notifications", "webhooks"] {
        assert!(
            dir.join(format!("blocks/{block}.block.json")).is_file(),
            "{block}"
        );
    }
    let check = run(&dir, &["check"]).await;
    assert!(check.is_ok(), "check: {check:?}");
    assert!(
        !check.unwrap().contains("no-undo"),
        "the via steps exclude each other"
    );
    // `check` reads the workflow: a node no block has fails it.
    let path = dir.join("workflows/v1/alerts/notify/notify.json");
    let good = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, good.replace("webhooks/deliver@1", "webhooks/nope@1")).unwrap();
    assert!(
        run(&dir, &["check"]).await.is_err(),
        "check sees the notify workflow"
    );
    std::fs::write(&path, good).unwrap();
    // A second run keeps the app's own rules.
    let again = run(&dir, &["obs", "add", "alerting", "--backend", "blok"])
        .await
        .unwrap();
    assert!(again.contains("exists: left as it is"), "{again}");
}

#[tokio::test]
async fn prometheus_stays_the_default_and_bad_options_are_refused() {
    let dir = new_app("prom").await;
    run(&dir, &["obs", "add", "alerting"]).await.unwrap();
    assert!(dir.join("observability/alerts/blok-alerts.yml").is_file());
    assert!(!dir.join("alerts/rules.json").exists());
    for args in [
        &["obs", "add", "alerting", "--backend", "grafana"][..],
        &["obs", "add", "alerting", "--notify", "mail:a@b.c"][..],
        &["obs", "add", "tracing", "--backend", "blok"][..],
        &["obs", "add", "metrics", "--backend", "grafana"][..],
        &[
            "obs",
            "add",
            "alerting",
            "--backend",
            "blok",
            "--notify",
            "sms:+5511",
        ][..],
        &[
            "obs",
            "add",
            "alerting",
            "--backend",
            "blok",
            "--notify",
            "mail:nobody",
        ][..],
    ] {
        let err = run(&dir, args).await.unwrap_err();
        assert_eq!(err.code, "invalid_input", "{args:?}: {err:?}");
    }
}
