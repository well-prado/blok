//! What ties the workflows of an app together: one calls another, starts it, or puts something on a
//! queue, a stream or a channel another one takes from. It is read from the workflows as written,
//! so what a node's own code sends is not here.

use blok_domain::{Branch, Entry, FailureKind, Step, Workflow};
use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Link {
    /// `call`, `start`, `queue`, `stream`, `channel`, or what a route hands over: `lines`,
    /// `frames`, `refused`; or `runs`: `to` is told when a run of `from` goes wrong.
    kind: &'static str,
    from: String,
    /// The step that does it, by its JSON pointer in `from`; none for what the trigger hands over.
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<String>,
    /// The queue, stream or channel between them, as `from` writes it.
    #[serde(skip_serializing_if = "Option::is_none")]
    through: Option<String>,
    /// `None`: no workflow here takes it, or `why` is `dynamic`.
    to: Option<String>,
    /// `dynamic`: the name is only known when it runs.
    #[serde(skip_serializing_if = "Option::is_none")]
    why: Option<&'static str>,
}

impl Link {
    pub(super) fn touches(&self, id: &str) -> bool {
        self.from == id || self.to.as_deref() == Some(id)
    }
}

/// Every link between `workflows`, in their order and, in each, in its steps' order.
pub(super) fn of(workflows: &[(String, Workflow)]) -> Vec<Link> {
    let mut all = Vec::new();
    for (id, workflow) in workflows {
        let mut from = From {
            id,
            workflows,
            links: &mut all,
        };
        from.trigger(workflow);
        from.heard(workflow);
        each_step(&workflow.steps, "/steps", &mut |step, at| {
            from.step(step, at);
        });
    }
    all
}

/// Every step in `entries`, wherever it is, with its JSON pointer; `at` is theirs.
pub(super) fn each_step<'a>(entries: &'a [Entry], at: &str, see: &mut dyn FnMut(&'a Step, &str)) {
    for (idx, entry) in entries.iter().enumerate() {
        let at = format!("{at}/{idx}");
        match entry {
            Entry::Step(step) => {
                see(step, &at);
                for (key, entries) in [("onError", &step.on_error), ("undo", &step.undo)] {
                    if let Some(entries) = entries {
                        each_step(entries, &format!("{at}/{key}"), see);
                    }
                }
            }
            Entry::Conditions { conditions } => {
                for (idx, branch) in conditions.iter().enumerate() {
                    let (steps, key) = match branch {
                        Branch::If { steps, .. } => (steps, "steps"),
                        Branch::Else { steps } => (steps, "else"),
                    };
                    each_step(steps, &format!("{at}/conditions/{idx}/{key}"), see);
                }
            }
            Entry::Parallel { parallel } => each_step(parallel, &format!("{at}/parallel"), see),
            Entry::Transaction(tx) => each_step(&tx.steps, &format!("{at}/steps"), see),
            Entry::Wait(_) | Entry::Fail(_) => {}
        }
    }
}

struct From<'a> {
    id: &'a str,
    workflows: &'a [(String, Workflow)],
    links: &'a mut Vec<Link>,
}

impl From<'_> {
    fn trigger(&mut self, workflow: &Workflow) {
        let Some(http) = workflow.trigger.as_ref().and_then(|t| t.http.as_ref()) else {
            return;
        };
        let handed = [
            ("lines", http.lines.as_ref().map(|lines| &lines.run)),
            ("frames", http.frames.as_ref().map(|frames| &frames.run)),
            ("refused", http.refused.as_ref().map(|refused| &refused.run)),
        ];
        for (kind, run) in handed {
            if let Some(run) = run {
                self.workflow(kind, None, run);
            }
        }
    }

    /// The workflows whose `runs` trigger hears about this one. An alert that fails starts no other
    /// (BLOK-418), so one that listens is heard by nobody.
    fn heard(&mut self, workflow: &Workflow) {
        let listens = |workflow: &Workflow| workflow.trigger.as_ref()?.runs.clone();
        if listens(workflow).is_some() {
            return;
        }
        let kinds = [
            FailureKind::Failed,
            FailureKind::Stuck,
            FailureKind::DeadlineMissed,
        ];
        for (to, listener) in self.workflows {
            let hears =
                listens(listener).is_some_and(|on| kinds.iter().any(|k| on.hears(*k, self.id)));
            if hears {
                self.workflow("runs", None, to);
            }
        }
    }

    fn step(&mut self, step: &Step, at: &str) {
        let input = |key: &str| {
            let found = step.inputs.iter().find(|(name, _)| *name == key);
            found.map(|(_, value)| value)
        };
        let texts = |key: &str| match input(key) {
            Some(Value::String(text)) => vec![text.clone()],
            Some(Value::Array(many)) => many
                .iter()
                .filter_map(|one| one.as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        };
        match step.node.as_str() {
            "run/start@1" => {
                for id in texts("workflow") {
                    self.workflow("start", Some(at), &id);
                }
            }
            "queue/enqueue@1" => self.through("queue", at, texts("queue")),
            "stream/append@1" | "stream/append-batch@1" => {
                self.through("stream", at, texts("stream"));
            }
            "realtime/publish@1" => {
                let mut told = texts("channel");
                told.extend(texts("channels"));
                self.through("channel", at, told);
            }
            node if self.workflows.iter().any(|(id, _)| id == node) => {
                self.workflow("call", Some(at), node);
            }
            _ => {}
        }
    }

    fn workflow(&mut self, kind: &'static str, at: Option<&str>, id: &str) {
        let known = self.workflows.iter().any(|(known, _)| known == id);
        self.links.push(Link {
            kind,
            from: self.id.to_owned(),
            at: at.map(str::to_owned),
            // The name nobody answers to is what the person has to see.
            through: (!known).then(|| id.to_owned()),
            to: known.then(|| id.to_owned()),
            why: (!known && id.contains("${")).then_some("dynamic"),
        });
    }

    fn through(&mut self, kind: &'static str, at: &str, names: Vec<String>) {
        for name in names {
            let takers: Vec<&str> = self
                .workflows
                .iter()
                .filter(|(_, workflow)| takes(workflow, kind, &name))
                .map(|(id, _)| id.as_str())
                .collect();
            let link = |to: Option<&str>| Link {
                kind,
                from: self.id.to_owned(),
                at: Some(at.to_owned()),
                through: Some(name.clone()),
                to: to.map(str::to_owned),
                why: (to.is_none() && name.contains("${")).then_some("dynamic"),
            };
            if takers.is_empty() {
                self.links.push(link(None));
            } else {
                self.links
                    .extend(takers.into_iter().map(|to| link(Some(to))));
            }
        }
    }
}

/// Whether a trigger of `workflow` takes from the queue, stream or channel `name`.
fn takes(workflow: &Workflow, kind: &str, name: &str) -> bool {
    let Some(trigger) = &workflow.trigger else {
        return false;
    };
    match kind {
        "queue" => trigger.queue.as_ref().is_some_and(|q| same(&q.name, name)),
        "stream" => trigger.stream.as_ref().is_some_and(|s| same(&s.name, name)),
        _ => {
            let own = trigger.channel.iter().flat_map(|channel| &channel.on);
            let http = trigger.http.as_ref().and_then(|http| http.live.as_ref());
            let live = http.into_iter().flat_map(|live| &live.on);
            own.chain(live).any(|on| same(on, name))
        }
    }
}

/// Whether a trigger on `taken` may hear what is sent to `sent`: `run:${request.params.id}` hears
/// `run:${order.id}` and `run:42`. A name that is all template could be anything, and says nothing.
fn same(taken: &str, sent: &str) -> bool {
    let (taken, sent) = (shape(taken), shape(sent));
    let open = taken == "\0" || sent == "\0";
    !open && (covers(&taken, &sent) || covers(&sent, &taken))
}

/// Whether `name` fits `pattern`, whose marks stand for any text.
fn covers(pattern: &str, name: &str) -> bool {
    let mut parts = pattern.split('\0');
    let Some(mut rest) = parts.next().and_then(|first| name.strip_prefix(first)) else {
        return false;
    };
    let Some(last) = parts.next_back() else {
        return rest.is_empty();
    };
    for part in parts {
        let Some((_, after)) = rest.split_once(part) else {
            return false;
        };
        rest = after;
    }
    rest.ends_with(last)
}

/// The name with each `${..}` as one mark.
fn shape(name: &str) -> String {
    let mut out = String::new();
    let mut rest = name;
    while let Some((before, template)) = rest.split_once("${") {
        out.push_str(before);
        out.push('\0');
        rest = template.split_once('}').map_or("", |(_, after)| after);
    }
    out + rest
}

#[cfg(test)]
mod tests {
    use super::same;

    #[test]
    fn a_channel_is_the_same_by_what_is_written_around_its_templates() {
        assert!(same("jobs", "jobs"));
        assert!(same("run:${request.params.id}", "run:${order.id}"));
        assert!(same("run:${request.params.id}", "run:42"));
        assert!(same("org:${a}:run:${b}", "org:7:run:${c}"));
        assert!(!same("org:${a}:run:${b}", "org:7:job:${c}"));
        assert!(!same("jobs", "jobs2"));
        assert!(!same("run:${request.params.id}", "page:${order.id}"));
        assert!(!same("${request.query.c}", "${order.channel}"));
        assert!(!same("jobs", "${order.queue}"));
    }
}
