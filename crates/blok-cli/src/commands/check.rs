//! What `blokctl check` found, as text and as `--json` (BLOK-443): each problem and warning with
//! its code, its place (workflow, entry, field, file and lines) and what to do.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::{BlokError, ErrorCategory, Problem};
use serde_json::{Value, json};

use crate::commands::services::local_services;
use crate::commands::workflow::{Checked, check_project};
use crate::project::{BlokProjectConfig, LoadedProject};

/// The problems and warnings of one check, and the warnings as the terminal shows them.
#[derive(Debug, Default)]
pub(crate) struct Report {
    pub problems: Vec<Problem>,
    pub warnings: Vec<Problem>,
    pub text: String,
}

impl Report {
    /// Lines that stop the check. `hint` is what to do when a line does not say it.
    pub(crate) fn errors(&mut self, code: &'static str, hint: &str, lines: Vec<String>) {
        let problems = lines.into_iter().map(|line| Problem::new(code, hint, line));
        self.problems.extend(problems);
    }

    /// Findings that warn under `head`, or stop the check where the project asks for that.
    pub(crate) fn findings(&mut self, strict: bool, head: &str, found: Vec<Problem>) {
        if strict {
            self.problems.extend(found.into_iter().map(Problem::error));
            return;
        }
        if found.is_empty() {
            return;
        }
        self.text.push_str(head);
        for problem in &found {
            let _ = writeln!(self.text, "  warning: {problem}");
        }
        self.warnings
            .extend(found.into_iter().map(Problem::warning));
    }

    /// The report as JSON, once each problem says its file.
    fn json(self, project_dir: &Path, loaded: Option<&LoadedProject>) -> Value {
        let ok = self.problems.is_empty();
        let all = self.problems.into_iter().chain(self.warnings);
        let problems: Vec<Problem> = all
            .map(|problem| in_project(problem, project_dir, loaded))
            .collect();
        json!({
            "ok": ok,
            "workflows": loaded.map(|l| l.workflows.len()),
            "nodes": loaded.map(|l| l.contracts.len()),
            "problems": problems,
        })
    }
}

/// `blokctl check --json`: one report, or one for each service of a project of services.
pub async fn cmd_check_json(project_dir: &Path, db: Option<&str>) -> Result<String, BlokError> {
    let services = local_services(project_dir);
    let report = if services.is_empty() {
        check_one(project_dir, &[], db).await
    } else {
        let root = BlokProjectConfig::load(project_dir)?;
        let mut own = Report::default();
        let hint = "Fix it in blok.json \"services\".";
        own.errors("bad-service", hint, root.service_problems(project_dir));
        let names: Vec<String> = root.services.keys().cloned().collect();
        let mut out = own.json(project_dir, None);
        let mut reports = serde_json::Map::new();
        for service in &services {
            let report = Box::pin(check_one(&service.dir, &names, db)).await;
            if report["ok"] != true {
                out["ok"] = Value::Bool(false);
            }
            reports.insert(service.name.clone(), report);
        }
        out["services"] = Value::Object(reports);
        out
    };
    let text = format!("{report:#}\n");
    if report["ok"] == true {
        return Ok(text);
    }
    let category = ErrorCategory::Validation;
    Err(BlokError::new(
        "workflow_check_failed",
        text,
        "cli.check",
        category,
    ))
}

async fn check_one(project_dir: &Path, siblings: &[String], db: Option<&str>) -> Value {
    match check_project(project_dir, siblings, db).await {
        Ok(Checked { loaded, report, .. }) => report.json(project_dir, Some(&loaded)),
        Err(err) => {
            // A file that does not read: nothing after it was checked.
            let hint = "Fix the file; the rest of the project is checked once it reads.";
            let mut report = Report::default();
            report.errors("unreadable-file", hint, vec![err.message]);
            report.json(project_dir, None)
        }
    }
}

/// `problem` with the file it is in, and its entry's pointer and lines there.
fn in_project(problem: Problem, dir: &Path, loaded: Option<&LoadedProject>) -> Problem {
    let mut problem = match loaded {
        Some(loaded) if problem.workflow.is_none() => problem.placed(&loaded.workflows),
        _ => problem,
    };
    let sources = loaded.map(|l| l.workflow_reader.sources());
    let source = problem.workflow.as_ref().and_then(|id| sources?.get(id));
    if let Some(source) = source {
        source.locate(&mut problem);
        return problem;
    }
    if problem.file.is_some() || problem.workflow.is_some() {
        return problem;
    }
    let node = loaded.and_then(|l| l.contract_paths.iter().find(|(id, _)| names(&problem, id)));
    if let Some((id, path)) = node {
        problem.node = Some(id.clone());
        problem.file = Some(shown(dir, path));
        return problem;
    }
    problem.file = named_file(&problem.message, dir);
    problem
}

fn names(problem: &Problem, id: &str) -> bool {
    let rest = problem.message.strip_prefix(id);
    rest.is_some_and(|rest| rest.starts_with([':', ' ']))
}

/// The first word of `message` that is a file of the project.
fn named_file(message: &str, dir: &Path) -> Option<String> {
    let words = message.split_whitespace();
    let words = words.map(|word| word.trim_matches(['"', '`', ':', ',', '.', '(', ')']));
    let mut paths = words.filter(|word| word.contains('.')).map(|word| {
        // `file:line:column`, as a Rust or TypeScript workflow's error starts.
        let file = word.split(':').next().unwrap_or(word);
        dir.join(file)
    });
    let found = paths.find(|path| path.starts_with(dir) && path.is_file())?;
    Some(shown(dir, &found))
}

/// `path` from the project's folder, with `/`.
fn shown(dir: &Path, path: &Path) -> String {
    let inside = path.strip_prefix(dir).unwrap_or(path);
    let parts: Vec<_> = inside.iter().map(|part| part.to_string_lossy()).collect();
    parts.join("/")
}
