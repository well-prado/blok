//! `blokctl mcp` (BLOK-427): an MCP server that lets an agent with no terminal build a BLOK
//! project. It works in drafts, copies of the project with no secret in them, and no tool brings a
//! draft into the project, publishes it or reads a connection: a person does, with `mcp apply` or
//! `mcp pr`.
//!
//! `server.rs` speaks the protocol, `tools.rs` runs the tools (described in `tools.json`),
//! `crate::draft` holds what may be written, `pull.rs` opens the pull request, `child.rs` runs
//! `blokctl` in a draft with none of this process's environment, `answer.rs` is the request a tool
//! sends to a workflow and `runs.rs` reads the runs of an app.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;

use crate::McpAction;

mod answer;
pub(crate) mod child;
pub(crate) mod guide;
mod pull;
pub(crate) mod runs;
mod server;
pub(crate) mod tools;

use crate::draft::{self, Draft, Proposed, digest, refused};

/// What a tool answers, or the error an agent reads.
type Answer = Result<String, BlokError>;

pub(crate) async fn execute(
    project: &Path,
    action: Option<McpAction>,
    app: &str,
    allow_code: bool,
) -> Answer {
    match action {
        None => {
            let tools = tools::Tools::new(project, app, allow_code)?;
            server::serve(tools).await?;
            Ok(String::new())
        }
        Some(McpAction::Drafts) => drafts(project),
        Some(McpAction::Diff { draft }) => diff(&Draft::open(project, &draft)?),
        Some(McpAction::Apply { draft, force }) => apply(&Draft::open(project, &draft)?, force),
        Some(McpAction::Pr {
            draft,
            base,
            branch,
        }) => pr(&Draft::open(project, &draft)?, project, base, branch),
        Some(McpAction::Discard { draft }) => {
            Draft::open(project, &draft)?.discard()?;
            Ok(format!("Deleted the draft {draft}.\n"))
        }
        Some(McpAction::Answer) => answer::from_stdin(project).await,
    }
}

fn drafts(project: &Path) -> Answer {
    let names = draft::list(project)?;
    if names.is_empty() {
        return Ok("No draft. An agent makes one through `blokctl mcp`.\n".to_owned());
    }
    let mut out = String::new();
    for name in names {
        let draft = Draft::open(project, &name)?;
        let changes = draft.changes()?;
        let state = match draft.card()?.proposed {
            Some(p) if p.digest == digest(&changes) => {
                format!("waits for you: {}", shown(&p.title))
            }
            Some(_) => "changed since it was proposed".to_owned(),
            None => "being written".to_owned(),
        };
        let _ = writeln!(out, "{name}  {} file(s)  {state}", changes.len());
    }
    out.push_str(
        "See one with `blokctl mcp diff <draft>`, bring it in with `blokctl mcp apply <draft>` or open a pull request with `blokctl mcp pr <draft>`.\n",
    );
    Ok(out)
}

fn diff(draft: &Draft) -> Answer {
    let mut out = String::new();
    if let Some(p) = draft.card()?.proposed {
        let _ = writeln!(out, "{}\n\n{}\n", shown(&p.title), shown(&p.description));
        for note in &p.notes {
            let _ = writeln!(out, "Note: {}", shown(note));
        }
    }
    out.push_str(&shown(&draft.review()?));
    Ok(out)
}

/// An agent's text on a person's terminal: with no control character, which could hide a line of
/// the change it shows.
fn shown(text: &str) -> String {
    let hides = |c: char| {
        (c.is_control() && c != '\n' && c != '\t')
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}')
    };
    text.chars()
        .fold(String::with_capacity(text.len()), |mut out, c| {
            if hides(c) {
                let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
            } else {
                out.push(c);
            }
            out
        })
}

/// What the agent proposed, when the draft still is what passed `check` and its tests.
fn as_proposed(draft: &Draft) -> Result<Proposed, BlokError> {
    let proposed = draft.card()?.proposed;
    proposed
        .filter(|p| draft.changes().is_ok_and(|c| digest(&c) == p.digest))
        .ok_or_else(|| {
            refused(
                "draft_not_proposed",
                format!(
                    "The agent did not propose the draft {} as it is now, so its check and tests may not pass.",
                    draft.name
                ),
            )
            .with_remediation("ask the agent to propose it")
        })
}

fn pr(draft: &Draft, project: &Path, base: Option<String>, branch: Option<String>) -> Answer {
    let proposed = as_proposed(draft)?;
    pull::open(project, draft, &proposed, pull::Ask { base, branch })
}

fn apply(draft: &Draft, force: bool) -> Answer {
    if !force {
        as_proposed(draft)
            .map_err(|e| e.with_remediation("ask the agent to propose it, or add --force"))?;
    }
    let changes = draft.apply()?;
    let mut out = String::new();
    for change in &changes {
        let _ = writeln!(out, "  {} {}", change.what(), change.path);
    }
    draft.discard()?;
    let _ = writeln!(
        out,
        "Applied {} file(s) to the project. Nothing is published: run `blokctl check` and `blokctl test`, then commit.",
        changes.len()
    );
    if changes.iter().any(|c| c.path == "package.json") {
        out.push_str("package.json changed: run `bun install`.\n");
    }
    Ok(out)
}
