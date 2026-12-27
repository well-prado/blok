#![allow(unknown_lints, clippy::assert_is_empty)]
//! Prometheus' alert state machine: pending until `for`, firing, resolved; flapping;
//! `keepFiringFor`; per label set alerts; repeat and resolved notifications; failed deliveries.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cognitive_complexity,
    clippy::too_many_lines
)]

mod common;

use blok_alerting::{
    AlertState, Evaluator, NotificationStatus, RESOLVED_RETENTION_MS, Via, load_rules,
};
use common::{FakeEngine, M, S, sample};

const EXPR: &str = "blok_journal_up == 0";

fn evaluator(rule: &str) -> Evaluator {
    let text = format!(
        r#"{{ "defaults": {{ "interval": "30s", "notify": [{{ "via": "mail", "to": "oncall@example.com" }}] }},
            "groups": [{{ "name": "durable", "rules": [{rule}] }}] }}"#
    );
    Evaluator::new(load_rules(&text).unwrap())
}

fn states(ev: &Evaluator) -> Vec<AlertState> {
    ev.alerts().map(|a| a.state).collect()
}

#[test]
fn pending_until_for_has_passed_then_firing_then_resolved() {
    let mut ev = evaluator(&format!(
        r#"{{ "alert": "BlokJournalDown", "expr": "{EXPR}", "for": "1m", "severity": "critical",
             "annotations": {{ "summary": "journal {{{{ $labels.instance }}}} down" }} }}"#
    ));
    let engine = FakeEngine::default();
    engine.set(
        EXPR,
        vec![sample(
            &[("__name__", "blok_journal_up"), ("instance", "a")],
            0.0,
        )],
    );

    let out = ev.evaluate_all(&engine, 0, &[]);
    assert_eq!(states(&ev), [AlertState::Pending]);
    assert!(out.notifications.is_empty());
    let alert = ev.alerts().next().unwrap();
    assert_eq!(alert.labels["alertname"], "BlokJournalDown");
    assert_eq!(alert.labels["severity"], "critical");
    assert!(!alert.labels.contains_key("__name__"));
    assert_eq!(alert.annotations["summary"], "journal a down");

    assert!(
        ev.evaluate_all(&engine, 30 * S, &[])
            .notifications
            .is_empty()
    );
    assert_eq!(states(&ev), [AlertState::Pending]);

    let out = ev.evaluate_all(&engine, M, &[]);
    assert_eq!(states(&ev), [AlertState::Firing]);
    assert_eq!(out.notifications.len(), 1);
    let n = &out.notifications[0];
    assert_eq!(n.status, NotificationStatus::Firing);
    assert_eq!(n.target.via, Via::Mail);
    assert_eq!(n.starts_at, M);
    assert_eq!(n.subject(), "[FIRING] BlokJournalDown: journal a down");

    // Still firing: no second notification before the repeat interval.
    assert!(
        ev.evaluate_all(&engine, 2 * M, &[])
            .notifications
            .is_empty()
    );

    engine.set(EXPR, vec![]);
    let out = ev.evaluate_all(&engine, 3 * M, &[]);
    assert_eq!(states(&ev), [AlertState::Inactive]);
    assert_eq!(out.notifications.len(), 1);
    assert_eq!(out.notifications[0].status, NotificationStatus::Resolved);
    assert_eq!(out.notifications[0].ends_at, Some(3 * M));
    assert_eq!(out.notifications[0].body()["status"], "resolved");

    // Resolved once, kept a while, then forgotten.
    assert!(
        ev.evaluate_all(&engine, 4 * M, &[])
            .notifications
            .is_empty()
    );
    let out = ev.evaluate_all(&engine, 3 * M + RESOLVED_RETENTION_MS, &[]);
    assert_eq!(out.removed.len(), 1);
    assert_eq!(ev.alerts().count(), 0);
}

#[test]
fn a_flapping_series_never_fires_while_pending_and_restarts_its_for() {
    let mut ev = evaluator(&format!(
        r#"{{ "alert": "Flap", "expr": "{EXPR}", "for": "2m" }}"#
    ));
    let engine = FakeEngine::default();
    let on = || vec![sample(&[("instance", "a")], 0.0)];
    engine.set(EXPR, on());
    ev.evaluate_all(&engine, 0, &[]);
    engine.set(EXPR, vec![]);
    let out = ev.evaluate_all(&engine, M, &[]);
    assert_eq!(
        out.removed.len(),
        1,
        "a pending alert that stops showing is dropped"
    );
    assert_eq!(ev.alerts().count(), 0);
    engine.set(EXPR, on());
    ev.evaluate_all(&engine, 90 * S, &[]);
    let out = ev.evaluate_all(&engine, 2 * M + 30 * S, &[]);
    assert!(
        out.notifications.is_empty(),
        "for counts from the new start"
    );
    assert_eq!(states(&ev), [AlertState::Pending]);
    let out = ev.evaluate_all(&engine, 3 * M + 30 * S, &[]);
    assert_eq!(states(&ev), [AlertState::Firing]);
    assert_eq!(out.notifications.len(), 1);
    assert_eq!(ev.alerts().next().unwrap().active_at, 90 * S);
}

#[test]
fn without_for_an_alert_fires_at_once() {
    let mut ev = evaluator(&format!(r#"{{ "alert": "Now", "expr": "{EXPR}" }}"#));
    let engine = FakeEngine::default();
    engine.set(EXPR, vec![sample(&[], 1.0)]);
    let out = ev.evaluate_all(&engine, 0, &[]);
    assert_eq!(states(&ev), [AlertState::Firing]);
    assert_eq!(out.notifications.len(), 1);
}

#[test]
fn keep_firing_for_holds_a_firing_alert_after_its_series_stops() {
    let mut ev = evaluator(&format!(
        r#"{{ "alert": "Held", "expr": "{EXPR}", "keepFiringFor": "2m" }}"#
    ));
    let engine = FakeEngine::default();
    engine.set(EXPR, vec![sample(&[("instance", "a")], 1.0)]);
    ev.evaluate_all(&engine, 0, &[]);
    engine.set(EXPR, vec![]);
    for at in [M, 2 * M + 59 * S] {
        let out = ev.evaluate_all(&engine, at, &[]);
        assert_eq!(states(&ev), [AlertState::Firing], "at {at}");
        assert!(out.notifications.is_empty());
    }
    // Back before keepFiringFor ran out: the hold is reset.
    engine.set(EXPR, vec![sample(&[("instance", "a")], 1.0)]);
    ev.evaluate_all(&engine, 3 * M, &[]);
    assert_eq!(ev.alerts().next().unwrap().keep_firing_since, None);
    engine.set(EXPR, vec![]);
    ev.evaluate_all(&engine, 4 * M, &[]);
    assert_eq!(states(&ev), [AlertState::Firing]);
    let out = ev.evaluate_all(&engine, 6 * M, &[]);
    assert_eq!(states(&ev), [AlertState::Inactive]);
    assert_eq!(out.notifications[0].status, NotificationStatus::Resolved);
}

#[test]
fn each_label_set_is_its_own_alert() {
    let mut ev = evaluator(&format!(
        r#"{{ "alert": "Lag", "expr": "{EXPR}", "annotations": {{ "summary": "{{{{ $labels.workflow }}}} waits {{{{ $value | humanize }}}} s" }} }}"#
    ));
    let engine = FakeEngine::default();
    engine.set(
        EXPR,
        vec![
            sample(&[("workflow", "pay")], 61.5),
            sample(&[("workflow", "ship")], 1500.0),
        ],
    );
    let out = ev.evaluate_all(&engine, 0, &[]);
    assert_eq!(ev.alerts().count(), 2);
    let mut summaries: Vec<String> = out
        .notifications
        .iter()
        .map(|n| n.annotations["summary"].clone())
        .collect();
    summaries.sort();
    assert_eq!(summaries, ["pay waits 61.5 s", "ship waits 1.5k s"]);
    engine.set(EXPR, vec![sample(&[("workflow", "pay")], 70.0)]);
    let out = ev.evaluate_all(&engine, M, &[]);
    assert_eq!(out.notifications.len(), 1, "only ship resolves");
    assert_eq!(out.notifications[0].labels["workflow"], "ship");
    let series = ev.alerts_series();
    assert!(series.iter().any(|s| s.labels["__name__"] == "ALERTS"
        && s.labels["alertstate"] == "firing"
        && s.labels["workflow"] == "pay"));
    assert!(series.iter().any(
        |s| s.labels["__name__"] == "ALERTS_FOR_STATE" && (s.value - 0.0).abs() < f64::EPSILON
    ));
}

#[test]
fn a_firing_alert_is_notified_again_every_repeat_interval() {
    let mut ev = evaluator(&format!(
        r#"{{ "alert": "Again", "expr": "{EXPR}", "repeatInterval": "10m" }}"#
    ));
    let engine = FakeEngine::default();
    engine.set(EXPR, vec![sample(&[], 1.0)]);
    let mut sent = Vec::new();
    for minute in 0..=21 {
        let out = ev.evaluate_all(&engine, minute * M, &[]);
        sent.extend(out.notifications.iter().map(|n| n.sent_at / M));
    }
    assert_eq!(sent, [0, 10, 20]);
}

#[test]
fn a_rule_whose_query_fails_keeps_its_alerts_and_reports_the_error() {
    let mut ev = evaluator(&format!(
        r#"{{ "alert": "Q", "expr": "{EXPR}", "for": "5m" }}"#
    ));
    let engine = FakeEngine::default();
    engine.set(EXPR, vec![sample(&[], 1.0)]);
    ev.evaluate_all(&engine, 0, &[]);
    engine.fail(EXPR, "unsupported_query");
    let out = ev.evaluate_all(&engine, M, &[]);
    assert_eq!(
        out.errors,
        [("durable/Q".to_owned(), "unsupported_query".to_owned())]
    );
    assert_eq!(states(&ev), [AlertState::Pending]);
    assert_eq!(ev.health()[0].health, "err");
}

#[test]
fn two_samples_with_one_label_set_after_the_rule_labels_are_an_error() {
    let mut ev = evaluator(&format!(
        r#"{{ "alert": "Dup", "expr": "{EXPR}", "labels": {{ "instance": "all" }} }}"#
    ));
    let engine = FakeEngine::default();
    engine.set(
        EXPR,
        vec![
            sample(&[("instance", "a")], 1.0),
            sample(&[("instance", "b")], 1.0),
        ],
    );
    let out = ev.evaluate_all(&engine, 0, &[]);
    assert_eq!(out.errors.len(), 1);
    assert_eq!(ev.alerts().count(), 0);
}

#[test]
fn a_failed_delivery_is_sent_again_next_evaluation() {
    let mut ev = evaluator(&format!(r#"{{ "alert": "Retry", "expr": "{EXPR}" }}"#));
    let engine = FakeEngine::default();
    engine.set(EXPR, vec![sample(&[], 1.0)]);
    let out = ev.evaluate_all(&engine, 0, &[]);
    assert!(ev.delivery_failed(&out.notifications[0]).is_some());
    let out = ev.evaluate_all(&engine, 30 * S, &[]);
    assert_eq!(out.notifications.len(), 1);
    assert_ne!(out.notifications[0].id, "", "a new id per send");
}

#[test]
fn groups_run_on_their_own_interval() {
    let text = r#"{ "groups": [
        { "name": "fast", "interval": "15s", "rules": [{ "alert": "A", "expr": "a" }] },
        { "name": "slow", "interval": "1m", "rules": [{ "alert": "B", "expr": "b" }] } ] }"#;
    let mut ev = Evaluator::new(load_rules(text).unwrap());
    let engine = FakeEngine::default();
    assert_eq!(ev.evaluate_due(&engine, 0, &[]).evaluated_rules, 2);
    assert_eq!(ev.evaluate_due(&engine, 15 * S, &[]).evaluated_rules, 1);
    assert_eq!(ev.evaluate_due(&engine, 20 * S, &[]).evaluated_rules, 0);
    assert_eq!(ev.next_due_at(), Some(30 * S));
    assert_eq!(ev.evaluate_due(&engine, M, &[]).evaluated_rules, 2);
}

#[test]
fn restored_alerts_carry_on_where_they_were() {
    let rule = format!(r#"{{ "alert": "Restart", "expr": "{EXPR}", "for": "2m" }}"#);
    let mut ev = evaluator(&rule);
    let engine = FakeEngine::default();
    engine.set(EXPR, vec![sample(&[], 1.0)]);
    ev.evaluate_all(&engine, 0, &[]);
    let saved: Vec<_> = ev.alerts().cloned().collect();
    let json = serde_json::to_string(&saved).unwrap();
    let mut again = evaluator(&rule);
    assert!(
        again
            .restore(serde_json::from_str(&json).unwrap())
            .is_empty()
    );
    let out = again.evaluate_all(&engine, 2 * M, &[]);
    assert_eq!(
        out.notifications.len(),
        1,
        "for counted from before the restart"
    );
    let other = evaluator(r#"{ "alert": "Other", "expr": "x" }"#);
    let mut other = other;
    assert_eq!(
        other.restore(saved).len(),
        1,
        "alerts of a rule gone are returned"
    );
}

/// BLOK-555: what a process that did not answer would have said is not known, so an alert may
/// start and none ends, nor does a pending one grow old enough to fire.
#[test]
fn while_somebody_is_missing_alerts_start_and_none_ends() {
    let mut ev = evaluator(&format!(
        r#"{{ "alert": "A", "expr": "{EXPR}" }}, {{ "alert": "B", "expr": "b", "for": "1m" }},
           {{ "alert": "C", "expr": "c" }}"#
    ));
    let mut engine = FakeEngine::default();
    engine.set(EXPR, vec![sample(&[], 0.0)]);
    engine.set("b", vec![sample(&[], 1.0)]);
    ev.evaluate_all(&engine, 0, &[]);

    engine.missing = Some("1 of 3 (x)".to_owned());
    engine.set(EXPR, vec![]);
    engine.set("b", vec![]);
    engine.set("c", vec![sample(&[], 1.0)]);
    let out = ev.evaluate_all(&engine, 10 * M, &[]);
    let (firing, pending) = (AlertState::Firing, AlertState::Pending);
    assert_eq!(states(&ev), [firing, pending, firing]);
    let told = out.notifications.iter().find(|n| n.alert == "C").unwrap();
    assert_eq!(told.annotations["missing"], "1 of 3 (x)");
    assert!(told.text().contains("Not counted: 1 of 3 (x)."));

    engine.missing = None;
    engine.set("c", vec![]);
    let out = ev.evaluate_all(&engine, 11 * M, &[]);
    assert_eq!(states(&ev), [AlertState::Inactive, AlertState::Inactive]);
    assert_eq!(out.notifications.len(), 2);
    assert!(
        !out.notifications
            .iter()
            .any(|n| n.text().contains("Not counted"))
    );
}
