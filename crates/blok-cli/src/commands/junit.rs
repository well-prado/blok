//! `blokctl test --junit <file>`: the report as `JUnit` XML, which CI services (GitHub Actions
//! reporters, GitLab, Jenkins, Azure Pipelines) read. One `<testsuite>` per test file.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;

use crate::commands::node_test::TestReport;
use crate::project::cli_io;

/// Writes `report` to `path` as `JUnit` XML, creating the folder it goes in.
pub(crate) fn write(path: &Path, report: &TestReport) -> Result<(), BlokError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| cli_io("mkdir junit folder", &e))?;
    }
    std::fs::write(path, render(report)).map_err(|e| cli_io("write junit report", &e))
}

/// The report as `JUnit` XML.
#[must_use]
pub fn render(report: &TestReport) -> String {
    let seconds = |ms: u128| format!("{}.{:03}", ms / 1000, ms % 1000);
    let total_ms: u128 = report
        .files
        .iter()
        .flat_map(|f| &f.cases)
        .map(|c| c.ms)
        .sum();
    let mut out = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    let _ = writeln!(
        out,
        "<testsuites name=\"blokctl test\" tests=\"{}\" failures=\"{}\" time=\"{}\">",
        report.passed + report.failed,
        report.failed,
        seconds(total_ms)
    );
    for file in &report.files {
        let failures = file.cases.iter().filter(|c| !c.ok).count();
        let ms: u128 = file.cases.iter().map(|c| c.ms).sum();
        let _ = writeln!(
            out,
            "  <testsuite name=\"{}\" file=\"{}\" tests=\"{}\" failures=\"{failures}\" time=\"{}\">",
            escape(&file.node),
            escape(&file.path),
            file.cases.len(),
            seconds(ms)
        );
        for case in &file.cases {
            let _ = write!(
                out,
                "    <testcase classname=\"{}\" name=\"{}\" time=\"{}\"",
                escape(&file.node),
                escape(&case.name),
                seconds(case.ms)
            );
            if case.ok {
                out.push_str("/>\n");
                continue;
            }
            let message = case.message.as_deref().unwrap_or("failed");
            let first = message.lines().next().unwrap_or("failed");
            let _ = writeln!(
                out,
                ">\n      <failure message=\"{}\">{}</failure>\n    </testcase>",
                escape(first),
                escape(message)
            );
        }
        out.push_str("  </testsuite>\n");
    }
    out.push_str("</testsuites>\n");
    out
}

/// XML text and attribute escaping; control characters XML 1.0 refuses are dropped.
fn escape(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t' | '\r'))
        .fold(String::with_capacity(raw.len()), |mut out, c| {
            match c {
                '&' => out.push_str("&amp;"),
                '<' => out.push_str("&lt;"),
                '>' => out.push_str("&gt;"),
                '"' => out.push_str("&quot;"),
                '\'' => out.push_str("&apos;"),
                '\n' => out.push_str("&#10;"),
                other => out.push(other),
            }
            out
        })
}

#[cfg(test)]
mod tests {
    use super::render;
    use crate::commands::node_test::{CaseReport, FileReport, TestReport};

    fn case(name: &str, ok: bool, message: Option<&str>) -> CaseReport {
        CaseReport {
            name: name.to_owned(),
            ok,
            ms: 1500,
            message: message.map(str::to_owned),
            seed: None,
            counterexample: None,
        }
    }

    #[test]
    fn suites_cases_and_failures_are_escaped_junit() {
        let mut report = TestReport::default();
        report.add(FileReport {
            path: "workflows/v1/orders/orders.test.json".to_owned(),
            node: "workflows/orders@1".to_owned(),
            cases: vec![
                case("creates <an> order", true, None),
                case(
                    "refuses \"bad\"",
                    false,
                    Some("expected status 422\n  got 200 & ok"),
                ),
            ],
        });
        let xml = render(&report);
        assert!(xml.contains(
            "<testsuites name=\"blokctl test\" tests=\"2\" failures=\"1\" time=\"3.000\">"
        ));
        assert!(xml.contains("<testcase classname=\"workflows/orders@1\" name=\"creates &lt;an&gt; order\" time=\"1.500\"/>"));
        assert!(xml.contains("<failure message=\"expected status 422\">expected status 422&#10;  got 200 &amp; ok</failure>"));
        assert!(xml.contains("name=\"refuses &quot;bad&quot;\""));
        assert!(xml.trim_end().ends_with("</testsuites>"));
    }
}
