//! `blokctl doctor --workflows`: what a reader of the project trips over in its workflows, which
//! `check` cannot know because they run fine: a copy of another workflow made only to answer one
//! more route, a name that is not the file's, a generated name (`user-invitations-91`), no
//! description, a write that takes any body. The rules of docs/guides/modular-projects.md that a
//! machine can check.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory, HttpMethod, Workflow, route_params};
use serde::Serialize;
use serde_json::json;

use crate::project::load_project_units;

/// Fewer entries than this are an answer (a constant, one refusal), not a copied behaviour.
const COPY_MIN_ENTRIES: usize = 2;

/// One thing the lint found about a workflow.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WorkflowFinding {
    pub workflow: String,
    pub code: &'static str,
    pub path: String,
    pub message: String,
}

/// `blokctl doctor --workflows [--json]`: fails while there is a finding.
pub fn cmd_doctor_workflows(project_dir: &Path, json: bool) -> Result<String, BlokError> {
    let loaded = load_project_units(project_dir)?;
    let findings = lint(&loaded.workflows, &loaded.workflow_paths, project_dir);
    let total = loaded.workflows.len();
    let text = if json {
        let report = json!({ "ok": findings.is_empty(), "workflows": total, "findings": findings });
        format!("{report:#}\n")
    } else {
        render(&findings, total)
    };
    if findings.is_empty() {
        return Ok(text);
    }
    Err(BlokError::new(
        "workflow_findings",
        text,
        "cli.doctor",
        ErrorCategory::Configuration,
    ))
}

fn lint(
    workflows: &[(String, Workflow)],
    paths: &BTreeMap<String, PathBuf>,
    project_dir: &Path,
) -> Vec<WorkflowFinding> {
    let mut findings = Vec::new();
    let mut add = |id: &str, code: &'static str, message: String| {
        let path = paths.get(id).map_or_else(String::new, |p| {
            let short = p.strip_prefix(project_dir).unwrap_or(p);
            short.display().to_string()
        });
        findings.push(WorkflowFinding {
            workflow: id.to_owned(),
            code,
            path,
            message,
        });
    };
    let mut seen: BTreeMap<String, &str> = BTreeMap::new();
    for (id, wf) in workflows {
        let slug = slug_of(id);
        if wf.name != slug {
            let message = format!("its name is \"{}\", and its file's is \"{slug}\"", wf.name);
            add(id, "name_path", message);
        }
        if is_numbered(slug) {
            let message = "its name ends in a number, like a generated one: say what it does";
            add(id, "numbered_name", message.to_owned());
        }
        if wf.description.as_deref().is_none_or(is_filler) {
            let message = "it has no description: one sentence on what it does for the caller";
            add(id, "no_description", message.to_owned());
        }
        if takes_any_body(wf) {
            let message = "it reads request.body and its trigger declares no \"body\" schema";
            add(id, "no_body_schema", message.to_owned());
        }
        if let Some(key) = copy_key(wf) {
            if let Some(first) = seen.get(&key) {
                let message = format!(
                    "it does what {first} does on another route: add the route to that one's trigger \"aliases\" and delete this file"
                );
                add(id, "copied_workflow", message);
            } else {
                seen.insert(key, id);
            }
        }
    }
    findings
}

/// `orders/create` for `workflows/orders/create@1`.
fn slug_of(id: &str) -> &str {
    let id = id.strip_prefix("workflows/").unwrap_or(id);
    id.rsplit_once('@').map_or(id, |(slug, _)| slug)
}

/// `user-invitations-91`, but not `list-v1`.
fn is_numbered(slug: &str) -> bool {
    slug.rsplit_once('-')
        .is_some_and(|(_, last)| !last.is_empty() && last.bytes().all(|b| b.is_ascii_digit()))
}

/// Nothing, or the sentence `blokctl new workflow` writes.
fn is_filler(description: &str) -> bool {
    let text = description.trim();
    text.is_empty() || (text.starts_with("Workflow ") && text.split(' ').count() == 2)
}

fn takes_any_body(wf: &Workflow) -> bool {
    let Some(http) = wf.trigger.as_ref().and_then(|t| t.http.as_ref()) else {
        return false;
    };
    let writes = matches!(
        http.method,
        HttpMethod::Post | HttpMethod::Put | HttpMethod::Patch
    );
    writes
        && http.body.is_none()
        // Its body is lines of JSON, which no `body` schema may describe.
        && http.lines.is_none()
        && serde_json::to_string(&(&wf.steps, &wf.result, &wf.response))
            .is_ok_and(|text| text.contains("request.body"))
}

/// What the workflow does and for whom, its routes and its names left out: two http workflows with
/// one key are one behaviour written twice.
fn copy_key(wf: &Workflow) -> Option<String> {
    wf.trigger.as_ref()?.http.as_ref()?;
    if wf.steps.len() < COPY_MIN_ENTRIES {
        return None;
    }
    let mut value = serde_json::to_value(wf).ok()?;
    let whole = value.as_object_mut()?;
    for key in ["$schema", "name", "description", "version"] {
        whole.remove(key);
    }
    let http = value.pointer_mut("/trigger/http")?;
    for key in ["method", "path", "aliases"] {
        http.as_object_mut()?.remove(key);
    }
    // An alias names the same parameters as its trigger's path, so a route with others needs a
    // workflow of its own.
    let path = &wf.trigger.as_ref()?.http.as_ref()?.path;
    Some(format!("{:?} {value}", route_params(path)))
}

fn render(findings: &[WorkflowFinding], total: usize) -> String {
    if findings.is_empty() {
        return format!("Workflows OK: {total} workflow(s), nothing to fix.\n");
    }
    let mut out = String::new();
    for f in findings {
        let _ = writeln!(
            out,
            "  ✗ {} [{}] {}: {}",
            f.workflow, f.code, f.path, f.message
        );
    }
    let _ = writeln!(
        out,
        "{} finding(s) in {total} workflow(s). What each rule is for: https://github.com/well-prado/blok/blob/main/docs/guides/modular-projects.md",
        findings.len()
    );
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn wf(name: &str, path: &str, extra: &serde_json::Value) -> (String, Workflow) {
        let mut whole = json!({
            "name": name,
            "description": "Lists the orders of the shop.",
            "trigger": { "http": { "method": "GET", "path": path } },
            "steps": [
                { "name": "access", "node": "shop/access@1" },
                { "name": "run", "node": "db/query@1", "inputs": { "query": "orders/list" } }
            ],
            "result": "${run.rows}"
        });
        for (key, value) in extra.as_object().unwrap() {
            whole[key] = value.clone();
        }
        let id = format!("workflows/{name}@1");
        (id, serde_json::from_value(whole).unwrap())
    }

    fn codes(workflows: &[(String, Workflow)]) -> Vec<(String, &'static str)> {
        lint(workflows, &BTreeMap::new(), Path::new("."))
            .into_iter()
            .map(|f| (f.workflow, f.code))
            .collect()
    }

    #[test]
    fn a_clean_workflow_has_no_finding() {
        assert_eq!(codes(&[wf("orders/list-v1", "/orders", &json!({}))]), []);
    }

    #[test]
    fn a_copy_on_another_route_points_at_the_first() {
        let first = wf("orders/list", "/orders", &json!({}));
        let copy = wf("orders/list-old", "/v1/orders", &json!({}));
        let closed = json!({ "trigger": { "http": { "method": "GET", "path": "/mine", "auth": { "mode": "required" } } } });
        // The same steps for signed-in callers only are another behaviour.
        let other = wf("orders/mine", "/mine", &closed);
        assert_eq!(
            codes(&[first, copy, other]),
            [("workflows/orders/list-old@1".to_owned(), "copied_workflow")]
        );
    }

    #[test]
    fn a_route_with_other_parameters_is_no_copy_an_alias_could_replace() {
        let by_org = wf("teams/list", "/orgs/:org/teams", &json!({}));
        let by_user = wf("teams/of-user", "/users/:user/teams", &json!({}));
        let same = wf("teams/old", "/v1/:org/teams", &json!({}));
        assert_eq!(
            codes(&[by_org, by_user, same]),
            [("workflows/teams/old@1".to_owned(), "copied_workflow")]
        );
    }

    #[test]
    fn names_descriptions_and_open_bodies_are_found() {
        let (_, mut renamed) = wf("orders/list", "/a", &json!({}));
        renamed.name = "ord-list".to_owned();
        let numbered = wf("orders/list-91", "/b", &json!({ "result": 1 }));
        let filler = json!({ "description": "Workflow orders/x.", "result": 2 });
        let filler = wf("orders/x", "/c", &filler);
        let open = json!({
            "trigger": { "http": { "method": "POST", "path": "/d" } },
            "result": "${request.body.id}"
        });
        let open = wf("orders/add", "/d", &open);
        // A body of lines takes no schema, so there is none to ask for.
        let lines = json!({
            "trigger": { "http": { "method": "POST", "path": "/e",
                "lines": { "run": "workflows/orders/items@1" } } },
            "result": "${request.body.lines}"
        });
        let import = [wf("orders/import", "/e", &lines)];
        assert_eq!(codes(&import), Vec::new());
        let found = codes(&[
            ("workflows/orders/list@1".to_owned(), renamed),
            numbered,
            filler,
            open,
        ]);
        let found: Vec<&str> = found.iter().map(|(_, code)| *code).collect();
        assert_eq!(
            found,
            [
                "name_path",
                "numbered_name",
                "no_description",
                "no_body_schema"
            ]
        );
    }
}
