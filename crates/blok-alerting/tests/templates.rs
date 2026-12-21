#![allow(unknown_lints, clippy::assert_is_empty)]
//! Annotation templates: labels, values and the humanize functions; unknown actions refused.
#![allow(clippy::unwrap_used)]

mod common;

use blok_alerting::{Template, TemplateData};
use common::labels;

fn render(text: &str, value: f64) -> String {
    let l = labels(&[("workflow", "pay"), ("instance", "10.0.0.1:3000")]);
    let ext = labels(&[("app", "shop")]);
    Template::parse(text).unwrap().render(&TemplateData {
        labels: &l,
        external_labels: &ext,
        value,
    })
}

#[test]
fn fills_labels_values_and_functions() {
    assert_eq!(
        render("{{ $labels.workflow }}: {{ $value }}", 3.0),
        "pay: 3"
    );
    assert_eq!(render("{{.Labels.workflow}} {{ .Value }}", 0.5), "pay 0.5");
    assert_eq!(
        render("{{ $value | humanizePercentage }} fail", 0.0234),
        "2.34% fail"
    );
    assert_eq!(
        render("p99 {{ $value | humanize }} ms", 2_345.6),
        "p99 2.346k ms"
    );
    assert_eq!(
        render("{{ $value | humanizeDuration }}", 1_000.0),
        "16m 40s"
    );
    assert_eq!(render("{{ $labels.missing }}|", 1.0), "|");
    assert_eq!(render("{{ $externalLabels.app | toUpper }}", 1.0), "SHOP");
    assert_eq!(render("{{- $labels.workflow -}}", 1.0), "pay");
    assert_eq!(render("no actions", 1.0), "no actions");
}

#[test]
fn refuses_what_it_does_not_understand() {
    for bad in [
        "{{ $labels.workflow | printf \"%s\" }}",
        "{{ range $labels }}",
        "{{ $value",
        "{{ $labels.bad-name }}",
    ] {
        assert!(Template::parse(bad).is_err(), "{bad}");
    }
}
