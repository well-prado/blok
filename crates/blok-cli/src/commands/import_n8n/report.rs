//! What the import says: how much of each workflow was translated, what to look at, what is
//! missing and which connections to create. In the terminal, in `import-n8n/<workflow>.md` and,
//! with `--json`, for a program.
use std::collections::BTreeMap;
use std::fmt::Write as _;

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Status {
    Translated,
    /// Translated, with something for a person to look at.
    Review,
    /// The step is there and fails, saying what is missing.
    Missing,
    /// Nothing leads to it, or it is turned off: it does not run in n8n either.
    NotUsed,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct Line {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub status: Status,
    /// The Node that does its work, when it is a ready one.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub became: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(super) struct Connection {
    pub name: String,
    pub provider: String,
    pub fields: Vec<String>,
    /// The credentials of n8n it stands for.
    pub was: Vec<String>,
    pub command: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(super) struct Report {
    pub workflow: String,
    pub group: String,
    /// Of the nodes that run, the part that was translated, in whole percent.
    pub percent: usize,
    pub translated: usize,
    pub review: usize,
    pub missing: usize,
    pub nodes: Vec<Line>,
    /// Lines the original draws back to an earlier node.
    pub loops: Vec<String>,
    pub connections: Vec<Connection>,
    /// Ready connectors for services with no translation.
    pub suggestions: BTreeMap<String, Vec<String>>,
    pub env: Vec<String>,
    pub workflows: Vec<String>,
    pub handlers: usize,
    pub notes: Vec<String>,
}

impl Report {
    pub(super) fn count(&mut self) {
        let of = |status| self.nodes.iter().filter(|l| l.status == status).count();
        self.review = of(Status::Review);
        self.missing = of(Status::Missing);
        self.translated = of(Status::Translated) + self.review;
        let all = self.translated + self.missing;
        self.percent = (self.translated * 100).checked_div(all).unwrap_or(100);
    }

    fn summary(&self) -> String {
        let mut out = format!(
            "{}% translated: {} of {} nodes",
            self.percent,
            self.translated,
            self.translated + self.missing
        );
        if self.review > 0 {
            let _ = write!(out, ", {} to review", self.review);
        }
        let missing = self.missing + self.loops.len();
        if missing > 0 {
            let _ = write!(out, ", {missing} missing");
        }
        out.push('.');
        out
    }

    /// The report as the terminal shows it.
    pub(super) fn text(&self) -> String {
        let mut out = format!("{}: {}\n", self.workflow, self.summary());
        let _ = writeln!(
            out,
            "  {} workflow file(s) in workflows/v1/{g}/, {} handler(s) in nodes/v1/{g}/",
            self.workflows.len(),
            self.handlers,
            g = self.group
        );
        for line in self.nodes.iter().filter(|l| l.status == Status::Missing) {
            let _ = writeln!(
                out,
                "  MISSING {} ({}): {}",
                line.name,
                line.kind,
                line.notes.join("; ")
            );
        }
        for line in &self.loops {
            let _ = writeln!(out, "  MISSING {line}");
        }
        for line in self.nodes.iter().filter(|l| l.status == Status::Review) {
            let _ = writeln!(
                out,
                "  REVIEW {} ({}): {}",
                line.name,
                line.kind,
                line.notes.join("; ")
            );
        }
        for c in &self.connections {
            let _ = writeln!(out, "  CONNECTION {}: {}", c.name, c.command);
        }
        for note in &self.notes {
            let _ = writeln!(out, "  {note}");
        }
        out
    }

    /// The report as the file kept in the project.
    pub(super) fn markdown(&self) -> String {
        let mut out = format!("# {} (from n8n)\n\n{}\n", self.workflow, self.summary());
        let missing: Vec<&Line> = self.of(Status::Missing);
        section(
            &mut out,
            "Missing",
            "Each of these steps is in the workflow and fails with `not_translated`. Write what it did, then take `pending` out of its options.",
            &missing,
        );
        if !self.loops.is_empty() {
            out.push_str("\n### Lines that go back\n\n");
            for line in &self.loops {
                let _ = writeln!(out, "- {line}");
            }
        }
        section(
            &mut out,
            "To review",
            "These run. Read each note once.",
            &self.of(Status::Review),
        );
        if !self.connections.is_empty() {
            out.push_str(
                "\n## Connections to create\n\nAn exported workflow has no credentials in it.\n\n",
            );
            for c in &self.connections {
                let was = if c.was.is_empty() {
                    String::new()
                } else {
                    format!(" (in n8n: {})", c.was.join(", "))
                };
                let _ = writeln!(
                    out,
                    "- `{}`{was}\n\n  ```sh\n  {}\n  ```",
                    c.name, c.command
                );
            }
        }
        if !self.suggestions.is_empty() {
            out.push_str("\n## Ready in the catalog\n\n");
            for (service, nodes) in &self.suggestions {
                let _ = writeln!(out, "- {service}: {}", nodes.join(", "));
            }
        }
        if !self.env.is_empty() {
            let _ = writeln!(
                out,
                "\n## Environment variables\n\nListed in `blok.json` `env`: {}.",
                self.env.join(", ")
            );
        }
        self.table(&mut out);
        for note in &self.notes {
            let _ = writeln!(out, "\n{note}");
        }
        out
    }

    fn of(&self, status: Status) -> Vec<&Line> {
        self.nodes.iter().filter(|l| l.status == status).collect()
    }

    fn table(&self, out: &mut String) {
        out.push_str(
            "\n## Every node\n\n| Node | In n8n | Here | State |\n| --- | --- | --- | --- |\n",
        );
        for line in &self.nodes {
            let state = match line.status {
                Status::Translated => "translated",
                Status::Review => "to review",
                Status::Missing => "missing",
                Status::NotUsed => "not used",
            };
            let here = if line.became.is_empty() {
                "a handler".to_owned()
            } else {
                line.became.clone()
            };
            let here = if matches!(line.status, Status::Translated | Status::Review) {
                here
            } else {
                String::new()
            };
            let name = line.name.replace('|', "\\|");
            let _ = writeln!(out, "| {name} | {} | {here} | {state} |", line.kind);
        }
        out.push_str("\nFiles:\n\n");
        for file in &self.workflows {
            let _ = writeln!(
                out,
                "- `workflows/v1/{g}/{file}/{file}.json`",
                g = self.group
            );
        }
    }
}

fn section(out: &mut String, title: &str, about: &str, lines: &[&Line]) {
    if lines.is_empty() {
        return;
    }
    let _ = write!(out, "\n## {title}\n\n{about}\n\n");
    for line in lines {
        let _ = writeln!(
            out,
            "- **{}** ({}): {}",
            line.name,
            line.kind,
            line.notes.join("; ")
        );
    }
}
