//! Execute Workflow: a workflow that calls another one of the same import.
use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::export::{Node, Workflow, slug};
use super::js::{Js, key, literal, wrap};
use super::made::{Arg, Call, Code, Made};
use super::service::{given, results, service};

/// Where the workflows of this import that another can call are, by n8n's id and by their name.
#[derive(Debug, Default)]
pub(super) struct Index(BTreeMap<String, String>);

impl Index {
    pub(super) fn of(all: &[Workflow]) -> Self {
        let mut index = BTreeMap::new();
        for wf in all {
            let called = |n: &&Node| n.kind == "executeWorkflowTrigger" && !n.disabled;
            if let Some(start) = wf.nodes.iter().find(called) {
                let id = format!("workflows/{}/{}@1", wf.slug, start.slug);
                index.insert(wf.name.clone(), id.clone());
                index.insert(wf.id.clone(), id);
            }
        }
        index.remove("");
        Self(index)
    }
}

/// A workflow written inside the node that calls it becomes one of the import.
pub(super) fn take_out(all: &mut Vec<Workflow>) {
    let mut at = 0;
    while at < all.len() {
        let mut inner = Vec::new();
        let (name, id) = (all[at].name.clone(), all[at].id.clone());
        for node in &mut all[at].nodes {
            let calls = matches!(node.kind.as_str(), "executeWorkflow" | "toolWorkflow");
            if !calls || node.word("source") != "parameter" {
                continue;
            }
            let written = node.word("workflowJson").trim_start_matches('=');
            let Ok(file) = serde_json::from_str::<Value>(written) else {
                continue;
            };
            let Ok(mut one) = super::export::read(&file, "") else {
                continue;
            };
            one.name = format!("{name} {}", node.name);
            one.slug = slug(&node.name, "workflow");
            one.id = format!("{id}/{name}/{}", node.slug);
            one.is_called();
            node.params["source"] = Value::Null;
            node.params["workflowId"] = json!({ "value": one.id });
            inner.push(one);
        }
        all.append(&mut inner);
        at += 1;
    }
}

/// The id here of the workflow a node calls, and whether it is the one it belongs to.
fn target<'a>(wf: &Workflow, node: &Node, index: &'a Index) -> Result<(&'a str, bool), String> {
    let picked = node.param("workflowId");
    let id = picked
        .as_str()
        .or_else(|| picked["value"].as_str())
        .unwrap_or("");
    let name = picked["cachedResultName"].as_str().unwrap_or(id);
    // n8n shows "Folder / Name" there.
    let own = id.contains("$workflow.id");
    let last = name.rsplit(" / ").next().unwrap_or(name);
    let found = [if own { &wf.name } else { id }, name, last]
        .into_iter()
        .find_map(|k| index.0.get(k));
    let Some(target) = found else {
        if id.is_empty() {
            return Err("it does not say which workflow it calls".to_owned());
        }
        return Err(format!(
            "it calls the workflow \"{name}\": give that file to the same import"
        ));
    };
    Ok((target, own))
}

/// The item it sends: the inputs written on the node, or the item that arrived.
fn item(node: &Node, js: &mut Js) -> String {
    let values = node.param("workflowInputs.value").as_object();
    let own: Vec<String> = values
        .into_iter()
        .flatten()
        .filter(|(_, v)| !v.is_null())
        .map(|(name, value)| format!("{}: {}", key(name), js.value(value)))
        .collect();
    if own.is_empty() {
        js.scope.insert("$json".to_owned());
        "$json".to_owned()
    } else {
        wrap("{ ", &own, " }")
    }
}

pub(super) fn translate(wf: &Workflow, node: &Node, index: &Index) -> Result<Made, String> {
    let (target, own) = target(wf, node, index)?;
    let mut js = Js::default();
    let mut review = Vec::new();
    let waits = node.param("options.waitForSubWorkflow") != &Value::Bool(false);
    // A run of its own: when nobody waits for it, and for a workflow that calls itself.
    let apart = !waits || own;
    let item = item(node, &mut js);
    js.scope.insert("$binary".to_owned());
    let mut call = format!("{{ items: [{{ json: {item}, binary: $binary }}] }}");
    let mut fields = vec!["items".to_owned()];
    if apart {
        call = format!(
            "{{ workflow: {}, input: {call}, wait: {waits} }}",
            literal(target)
        );
        fields = ["workflow", "input", "wait"].map(str::to_owned).to_vec();
        let caller = if waits {
            ", and a route that waits for it answers 202 with the run's id"
        } else {
            ""
        };
        review.push(format!(
            "it starts a run of its own, which `blokctl serve --workers` takes{caller}"
        ));
    }
    let together = node.word("mode") != "each";
    let mut prepare = Code::new("prepare", vec![Arg::Scoped(given(&call, None))], js);
    let mut after = Js::default();
    after.helpers.insert("called".to_owned());
    let mut after = results(
        match (apart, waits) {
            (false, _) => "called(out)",
            (true, true) => "called(out.output)",
            // The items that were sent go on.
            (true, false) => "called({ items: [input.sent.input.items] })",
        }
        .to_owned(),
        after,
    );
    if together {
        prepare.option("together", "true");
        after.option("together", "true");
    }
    let made = service(
        prepare,
        Call {
            node: if apart {
                "run/start@1".to_owned()
            } else {
                target.to_owned()
            },
            fields,
            connect: Vec::new(),
            retries: node.retries,
            catches: false,
            ..Call::default()
        },
        after,
    );
    Ok(Made {
        became: target.to_owned(),
        review,
        ..made
    })
}
