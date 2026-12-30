//! One thing `blokctl check` found, with its address (BLOK-443): the workflow, the entry, the field
//! in it, a code a program can match, and what to do about it. [`std::fmt::Display`] is the line the
//! terminal prints.

use std::fmt;

use serde::Serialize;

use crate::ir::{Branch, Entry, Workflow};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The project does not load with it.
    Error,
    Warning,
}

/// What the workflow checker finds. The names are part of `blokctl check --json`: one is added,
/// never renamed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    NoSteps,
    NoResult,
    UnknownNode,
    UnfitNode,
    UnknownField,
    MissingField,
    WrongType,
    NotAllowed,
    BadExpression,
    UnknownReference,
    MayNotHaveRun,
    MayBeNull,
    StepOff,
    AuthNotRequired,
    MissingConnection,
    BadConnection,
    BadName,
    DuplicateName,
    BadTime,
    BadWait,
    BadCatch,
    BadStream,
    InTransaction,
    BadResponse,
    BadTrigger,
    BadAuth,
    MissingStatus,
    RequestNotGiven,
    AlreadyTaken,
    CallsInCircle,
    CallsTooDeep,
    NeverStored,
}

impl Code {
    const fn name(self) -> &'static str {
        match self {
            Self::NoSteps => "no-steps",
            Self::NoResult => "no-result",
            Self::UnknownNode => "unknown-node",
            Self::UnfitNode => "unfit-node",
            Self::UnknownField => "unknown-field",
            Self::MissingField => "missing-field",
            Self::WrongType => "wrong-type",
            Self::NotAllowed => "not-allowed",
            Self::BadExpression => "bad-expression",
            Self::UnknownReference => "unknown-reference",
            Self::MayNotHaveRun => "may-not-have-run",
            Self::MayBeNull => "may-be-null",
            Self::StepOff => "step-off",
            Self::AuthNotRequired => "auth-not-required",
            Self::MissingConnection => "missing-connection",
            Self::BadConnection => "bad-connection",
            Self::BadName => "bad-name",
            Self::DuplicateName => "duplicate-name",
            Self::BadTime => "bad-time",
            Self::BadWait => "bad-wait",
            Self::BadCatch => "bad-catch",
            Self::BadStream => "bad-stream",
            Self::InTransaction => "in-transaction",
            Self::BadResponse => "bad-response",
            Self::BadTrigger => "bad-trigger",
            Self::BadAuth => "bad-auth",
            Self::MissingStatus => "missing-status",
            Self::RequestNotGiven => "request-not-given",
            Self::AlreadyTaken => "already-taken",
            Self::CallsInCircle => "calls-in-circle",
            Self::CallsTooDeep => "calls-too-deep",
            Self::NeverStored => "never-stored",
        }
    }

    /// What to do when the sentence itself does not say it.
    const fn hint(self) -> &'static str {
        match self {
            Self::NoSteps => "Add a step.",
            Self::NoResult => "Add a \"result\".",
            Self::UnknownNode => "Fix the id, or add the node: blokctl node search <words>.",
            Self::UnfitNode => "Use a node made for this place.",
            Self::UnknownField => "Take the field out, or fix its name.",
            Self::MissingField => "Fill it in.",
            Self::WrongType => "Give it a value of the kind that is taken there.",
            Self::NotAllowed => "Pick one of the values it takes.",
            Self::BadExpression => {
                "Write a value as ${step.field} and a condition as ${a.b} == \"x\"."
            }
            Self::UnknownReference => {
                "Read a field that a step before this one, or the request, has."
            }
            Self::MayNotHaveRun => "Read it after the step, under the same \"if\".",
            Self::MayBeNull => "Read it under an \"if\" that proves it is there.",
            Self::StepOff => "Turn that step on, or turn off what reads it too.",
            Self::AuthNotRequired => "Set the trigger's auth.mode to \"required\".",
            Self::MissingConnection => {
                "Bind it in the step's \"connect\": blokctl connection add <provider>."
            }
            Self::BadConnection => "Seal only a connection the node's contract lists.",
            Self::BadName => "Give it another name.",
            Self::DuplicateName => "Give one of them another name.",
            Self::BadTime => {
                "Write a duration as \"30s\", \"15m\" or \"2h\", and a date as 2026-01-31T09:00:00Z."
            }
            Self::BadWait => "Wait \"for\" a duration, \"until\" a date, or for an \"event\".",
            Self::BadCatch => "Catch only errors the step can fail with.",
            Self::BadStream => "Take the \"stream\" out of the step.",
            Self::InTransaction => "Move it out of the \"transaction\" block.",
            Self::BadResponse => "Fix it in the workflow's \"response\".",
            Self::BadTrigger => "Fix it in the workflow's \"trigger\".",
            Self::BadAuth => "Fix it in the trigger's \"auth\".",
            Self::MissingStatus => "Give the error a status in the trigger's \"errors\".",
            Self::RequestNotGiven => "Read it from ${request.body}, and send it there.",
            Self::AlreadyTaken => "Give one of the two workflows another.",
            Self::CallsInCircle => "Take out one of the calls that close the circle.",
            Self::CallsTooDeep => "Call the innermost workflows directly.",
            Self::NeverStored => "Put \"neverStore\" only on the steps that hold the content.",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Lines {
    pub first: u32,
    pub last: u32,
}

/// One problem, as `blokctl check --json` and Studio's API give it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Problem {
    pub code: &'static str,
    pub severity: Severity,
    /// `None`: it is in a file of the project that is no workflow, which the message names.
    pub workflow: Option<String>,
    /// The JSON pointer of the entry it is in: `/steps/2`.
    /// `None`: it is in the workflow itself, or two entries have the step's name.
    pub at: Option<String>,
    /// The step that entry is, or is inside.
    pub step: Option<String>,
    /// The field, from the entry (`inputs.to`), or from the workflow when there is no `at`
    /// (`trigger.http.path`).
    pub field: Option<String>,
    /// The node whose contract or handler it is in, when it is in no workflow.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    /// The file it is in, from the project's folder, when the caller knows it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The first and last line of the entry in `file`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lines: Option<Lines>,
    pub message: String,
    pub suggestion: String,
    #[serde(skip)]
    line: String,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.line)
    }
}

impl Problem {
    /// An error said in `line`, whose place the caller fills in. `hint` is what to do when the line
    /// does not say it.
    pub fn new(code: &'static str, hint: &str, line: impl Into<String>) -> Self {
        let line = line.into();
        let (message, fix) = split_fix(&line);
        Self {
            code,
            severity: Severity::Error,
            workflow: None,
            at: None,
            step: None,
            field: None,
            node: None,
            file: None,
            lines: None,
            message: message.to_owned(),
            suggestion: fix.unwrap_or(hint).to_owned(),
            line,
        }
    }

    pub(crate) fn of(code: Code, line: impl Into<String>) -> Self {
        Self::new(code.name(), code.hint(), line)
    }

    /// `of`, in the field of a workflow.
    pub(crate) fn in_field(code: Code, workflow: &str, field: &str, line: String) -> Self {
        Self {
            field: (!field.is_empty()).then(|| field.to_owned()),
            ..Self::of(code, line).in_workflow(workflow)
        }
    }

    /// Finds the place of a line that names it: `workflows/a@1: step "b": why`.
    #[must_use]
    pub fn placed(self, workflows: &[(String, Workflow)]) -> Self {
        let named = |id: &str| {
            let rest = self.line.strip_prefix(id)?;
            rest.starts_with([':', ' ']).then_some(rest)
        };
        let found = workflows
            .iter()
            .find_map(|(id, workflow)| Some((id, workflow, named(id)?)));
        let Some((id, workflow, rest)) = found else {
            return self;
        };
        let rest = rest.trim_start_matches([':', ' ']);
        let step = rest.strip_prefix("step \"").and_then(|r| r.split_once('"'));
        let step = step.map(|(name, _)| name.to_owned());
        self.in_workflow(id).in_step(step.as_deref(), workflow)
    }

    /// The line's workflow, whose id the message does not repeat.
    #[must_use]
    pub(crate) fn in_workflow(mut self, id: &str) -> Self {
        let own = self.message.strip_prefix(id);
        if let Some(rest) = own.and_then(|rest| rest.strip_prefix(": ")) {
            self.message = rest.to_owned();
        }
        self.workflow = Some(id.to_owned());
        self
    }

    /// The step of `workflow` it is about, with its address when only one entry has that name.
    #[must_use]
    pub(crate) fn in_step(mut self, step: Option<&str>, workflow: &Workflow) -> Self {
        self.at = step.and_then(|name| address(workflow, name));
        self.step = step.map(str::to_owned);
        self
    }

    /// The first step of `workflow` that calls `unit`, when it calls it itself.
    #[must_use]
    pub(crate) fn at_call(mut self, workflow: &Workflow, unit: &str) -> Self {
        let mut found = None;
        each_entry(&workflow.steps, "/steps", &mut |at, entry| {
            if let Entry::Step(step) = entry
                && step.node == unit
            {
                found.get_or_insert_with(|| (at.to_owned(), step.name.clone()));
            }
        });
        if let Some((at, step)) = found {
            (self.at, self.step) = (Some(at), Some(step));
            self.field = Some("node".to_owned());
        }
        self
    }

    #[must_use]
    pub const fn warning(mut self) -> Self {
        self.severity = Severity::Warning;
        self
    }

    #[must_use]
    pub const fn error(mut self) -> Self {
        self.severity = Severity::Error;
        self
    }

    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }

    /// Says it is of workflow `id`, on the terminal too.
    pub(crate) fn of_workflow(mut self, id: &str) -> Self {
        self.line = format!("{id}: {}", self.line);
        self.workflow = Some(id.to_owned());
        self
    }
}

/// The pointer in a workflow's file of the entry at `at` in the loaded workflow, which has `added`
/// entries before the file's (its access rule's step); `None` for one of those.
pub fn pointer_in_file(at: &str, added: usize) -> Option<String> {
    let rest = at.strip_prefix("/steps/")?;
    let (index, inside) = rest.find('/').map_or((rest, ""), |cut| rest.split_at(cut));
    let index = index.parse::<usize>().ok()?.checked_sub(added)?;
    Some(format!("/steps/{index}{inside}"))
}

/// A line's first sentence, and the ones after it, which say what to do.
fn split_fix(line: &str) -> (&str, Option<&str>) {
    let ends = line.match_indices(". ").map(|(at, _)| at);
    let fix = ends.map(|at| line.split_at(at + 1)).find(|(said, rest)| {
        let quoted = said.matches('"').count() % 2 == 1;
        !quoted && rest.trim_start().starts_with(char::is_uppercase)
    });
    fix.map_or((line, None), |(said, rest)| (said, Some(rest.trim_start())))
}

/// The JSON pointer of the only entry named `name`.
fn address(workflow: &Workflow, name: &str) -> Option<String> {
    let named = |entry: &Entry| match entry {
        Entry::Step(step) => step.name == name,
        Entry::Wait(wait) => wait.name.as_deref() == Some(name),
        _ => false,
    };
    let mut found = Vec::new();
    each_entry(&workflow.steps, "/steps", &mut |at, entry| {
        if named(entry) {
            found.push(at.to_owned());
        }
    });
    let only = found.len() == 1;
    found.pop().filter(|_| only)
}

/// Calls `each` with every entry of `list` and its JSON pointer, the nested ones included.
fn each_entry<'a>(entries: &'a [Entry], list: &str, each: &mut dyn FnMut(&str, &'a Entry)) {
    for (index, entry) in entries.iter().enumerate() {
        let at = format!("{list}/{index}");
        each(&at, entry);
        match entry {
            Entry::Step(step) => {
                for (key, inside) in [("onError", &step.on_error), ("undo", &step.undo)] {
                    let inside = inside.as_deref().unwrap_or_default();
                    each_entry(inside, &format!("{at}/{key}"), each);
                }
            }
            Entry::Wait(_) | Entry::Fail(_) => {}
            Entry::Parallel { parallel } => {
                each_entry(parallel, &format!("{at}/parallel"), each);
            }
            Entry::Transaction(tx) => each_entry(&tx.steps, &format!("{at}/steps"), each),
            Entry::Conditions { conditions } => {
                for (branch, one) in conditions.iter().enumerate() {
                    let (key, steps) = branch_list(one);
                    each_entry(steps, &format!("{at}/conditions/{branch}/{key}"), each);
                }
            }
        }
    }
}

/// The entries of a branch and the key they are under.
pub(crate) fn branch_list(branch: &Branch) -> (&'static str, &Vec<Entry>) {
    match branch {
        Branch::If { steps, .. } => ("steps", steps),
        Branch::Else { steps } => ("else", steps),
    }
}

/// Where the checker looks: how a sentence calls the place, and the field's path in its entry (or
/// in the workflow, outside any entry).
#[derive(Debug, Clone, Default)]
pub(crate) struct At {
    label: String,
    field: String,
}

impl fmt::Display for At {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label)
    }
}

impl At {
    pub(crate) fn new(label: impl Into<String>, field: impl Into<String>) -> Self {
        let (label, field) = (label.into(), field.into());
        Self { label, field }
    }

    /// A field no sentence names.
    pub(crate) fn field(field: impl Into<String>) -> Self {
        Self::new("", field)
    }

    /// The part `label` calls, at `field` inside this place.
    pub(crate) fn part(&self, label: &str, field: &str) -> Self {
        Self::new(format!("{}{label}", self.label), self.on(field).field)
    }

    /// This place, with the field narrowed to `field` in it.
    pub(crate) fn on(&self, field: &str) -> Self {
        let dot = if self.field.is_empty() { "" } else { "." };
        Self::new(self.label.clone(), format!("{}{dot}{field}", self.field))
    }

    pub(crate) fn item(&self, index: usize) -> Self {
        let step = format!("[{index}]");
        Self::new(
            format!("{}{step}", self.label),
            format!("{}{step}", self.field),
        )
    }

    pub(crate) fn key(&self, key: &str) -> Self {
        self.part(&format!(".{key}"), key)
    }

    /// The field, `None` when the place is the whole entry.
    pub(crate) fn path(&self) -> Option<String> {
        (!self.field.is_empty()).then(|| self.field.clone())
    }
}
