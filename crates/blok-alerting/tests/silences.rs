#![allow(unknown_lints, clippy::assert_is_empty)]
//! Silences: matching (=, !=, =~, !~), their window, validation, and a silenced alert stays
//! visible but is not notified, until the silence expires.
#![allow(clippy::unwrap_used, clippy::panic)]

mod common;

use blok_alerting::{AlertState, Evaluator, MatchOp, Matcher, Silence, SilenceState, load_rules};
use common::{FakeEngine, M, labels, sample};

fn silence(matchers: Vec<Matcher>, starts: i64, ends: i64) -> Silence {
    Silence {
        id: "sil_1".to_owned(),
        matchers,
        starts_at: starts,
        ends_at: ends,
        created_by: "ana".to_owned(),
        comment: "deploy".to_owned(),
        updated_at: 0,
    }
}

#[test]
fn matchers_compare_as_alertmanager_does() {
    let l = labels(&[
        ("alertname", "BlokJournalLag"),
        ("severity", "critical"),
        ("workflow", "pay"),
    ]);
    let ok = |m: &str| Matcher::parse(m).unwrap().compile().unwrap().matches(&l);
    assert!(ok(r#"severity="critical""#));
    assert!(ok(r#"severity!="warning""#));
    assert!(ok(r#"alertname=~"Blok.*""#));
    assert!(!ok(r#"alertname=~"Journal""#), "regexes are anchored");
    assert!(ok(r#"workflow!~"ship|refund""#));
    assert!(ok(r#"team="""#), "a missing label is the empty string");
    assert!(!ok("team=~.+"));
    assert!(Matcher::parse("severity").is_err());
    assert!(Matcher::parse("bad-name=x").is_err());
    assert!(Matcher::parse(r#"x=~"(""#).is_err());
    let m: Matcher = serde_json::from_str(r#"{ "name": "a", "op": "!~", "value": "b" }"#).unwrap();
    assert_eq!(m.op, MatchOp::NotRegex);
    assert_eq!(m.to_string(), "a!~\"b\"");
}

#[test]
fn a_silence_holds_only_inside_its_window_and_when_every_matcher_matches() {
    let s = silence(
        vec![
            Matcher::new("alertname", MatchOp::Equal, "Lag"),
            Matcher::new("workflow", MatchOp::Regex, "pay|ship"),
        ],
        10 * M,
        20 * M,
    );
    let l = labels(&[("alertname", "Lag"), ("workflow", "pay")]);
    assert_eq!(s.state(5 * M), SilenceState::Pending);
    assert!(!s.silences(&l, 5 * M));
    assert!(s.silences(&l, 10 * M));
    assert!(!s.silences(
        &labels(&[("alertname", "Lag"), ("workflow", "refund")]),
        15 * M
    ));
    assert_eq!(s.state(20 * M), SilenceState::Expired);
    assert!(!s.silences(&l, 20 * M));
}

#[test]
fn invalid_silences_are_refused() {
    let any = || vec![Matcher::new("alertname", MatchOp::Equal, "X")];
    assert!(silence(any(), 0, M).validate().is_ok());
    assert!(
        silence(any(), M, M).validate().is_err(),
        "ends after it starts"
    );
    assert!(silence(vec![], 0, M).validate().is_err(), "a matcher");
    let everything = vec![Matcher::new("alertname", MatchOp::Regex, ".*")];
    assert!(
        silence(everything, 0, M).validate().is_err(),
        "not everything"
    );
    let mut anon = silence(any(), 0, M);
    anon.created_by = " ".to_owned();
    assert!(anon.validate().is_err(), "an author");
}

#[test]
fn a_silenced_alert_is_visible_but_not_notified_until_the_silence_ends() {
    let rules = load_rules(
        r#"{ "groups": [{ "name": "g", "rules": [{ "alert": "Lag", "expr": "lag > 60",
              "notify": [{ "via": "webhooks", "url": "https://h.example/a" }] }] }] }"#,
    )
    .unwrap();
    let mut ev = Evaluator::new(rules);
    let engine = FakeEngine::default();
    engine.set("lag > 60", vec![sample(&[("workflow", "pay")], 90.0)]);
    let sil = vec![silence(
        vec![Matcher::new("workflow", MatchOp::Equal, "pay")],
        0,
        10 * M,
    )];
    let out = ev.evaluate_all(&engine, M, &sil);
    assert!(out.notifications.is_empty());
    let views = ev.views(M, &sil);
    assert_eq!(views[0].alert.state, AlertState::Firing);
    assert_eq!(views[0].status, "silenced");
    assert_eq!(views[0].silenced_by, ["sil_1"]);
    assert!(
        ev.evaluate_all(&engine, 5 * M, &sil)
            .notifications
            .is_empty()
    );
    let out = ev.evaluate_all(&engine, 10 * M, &sil);
    assert_eq!(
        out.notifications.len(),
        1,
        "notified once the silence expired"
    );
    assert_eq!(ev.views(10 * M, &sil)[0].status, "firing");
    // A silence of an alert that was never notified hides its end too.
    engine.set("lag > 60", vec![]);
    let out = ev.evaluate_all(&engine, 11 * M, &sil);
    assert_eq!(
        out.notifications.len(),
        1,
        "its end is notified: it was sent"
    );
}
