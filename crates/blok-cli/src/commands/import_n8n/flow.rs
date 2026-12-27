//! Puts the translated nodes together: one workflow file for each trigger, one more for each loop.
//! A step gets the items of the ones before it; a branch with no items goes through its steps with
//! an empty list, so nothing is skipped by an `if`.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Value, json};

use super::export::{Link as Line, Workflow};
use super::made::{Arg, Call, Code, Link, Made, Shape};
use super::triggers::{Answer, Start};

/// The name of the handler after a call: the last one is the node's own.
pub(super) fn link_name(slug: &str, link: &Link, last: bool) -> String {
    if last {
        slug.to_owned()
    } else if link.then.make == "onward" {
        format!("{slug}-{}-done", link.name)
    } else {
        format!("{slug}-{}", link.then.make)
    }
}

/// Everything the importer writes for one exported workflow.
#[derive(Default)]
pub(super) struct Output {
    /// `workflows/v1/<group>/<name>/<name>.json`.
    pub workflows: BTreeMap<String, Value>,
    /// `nodes/v1/<group>/<name>/`, by name.
    pub nodes: BTreeMap<String, Code>,
    /// What the report says of the loops drawn with arrows.
    pub notes: Vec<String>,
    /// The nodes that found a place in a workflow.
    pub placed: BTreeSet<usize>,
}

pub(super) struct Flow<'a> {
    pub wf: &'a Workflow,
    pub made: &'a mut [Made],
    pub out: Output,
    /// What the files of this trigger's loops start with.
    pub(super) prefix: String,
    /// The lines back to the start of a loop drawn with arrows, which its turns stand for.
    pub(super) cut: Vec<Line>,
}

/// The run's own address in a loop's file, which the one around it gives.
pub(super) const ADDRESS_IN: &str = "${request.body.address}";
const ADDRESS_MADE: &str = "${address.id}";

/// One workflow file being written.
#[derive(Default)]
pub(super) struct Space {
    /// The templates of a node's items, by output.
    pub sources: HashMap<usize, Vec<Vec<String>>>,
    /// The same, for a step that reads them by the node's name.
    pub named: HashMap<usize, Value>,
    /// What gets to an input of a node from outside the file.
    pub given: HashMap<(usize, usize), String>,
    pub in_loop: bool,
    /// Where the run's own address is read.
    pub address: &'static str,
    /// What the model filled, in the workflow of an agent's tool.
    pub ai: Option<Value>,
    /// The nodes of the file around it whose items it reads.
    pub needs: BTreeSet<usize>,
    pub entries: Vec<Value>,
    /// The steps that answer the webhook.
    pub answers: Vec<String>,
}

pub(super) struct Loop {
    pub node: usize,
    pub body: BTreeSet<usize>,
    /// Whether the body comes back for the next batch.
    pub closed: bool,
}

impl<'a> Flow<'a> {
    pub(super) fn new(wf: &'a Workflow, made: &'a mut [Made]) -> Self {
        Self {
            wf,
            made,
            out: Output::default(),
            prefix: String::new(),
            cut: Vec::new(),
        }
    }

    /// The lines between nodes, without the ones that a loop's turns stand for.
    pub(super) fn links(&self) -> impl Iterator<Item = &Line> {
        let gone = |l: &&Line| !self.cut.contains(l);
        self.wf.links.iter().filter(gone)
    }

    pub(super) fn slug(&self, node: usize) -> &str {
        &self.wf.nodes[node].slug
    }

    fn id(&self, name: &str) -> String {
        format!("{}/{name}@1", self.wf.slug)
    }

    /// Writes the workflow one trigger starts.
    pub(super) fn trigger(&mut self, at: usize, start: &Start, several: bool) {
        if start.server.is_some() {
            // Its tools are the workflows.
            self.out.placed.insert(at);
            return;
        }
        let slug = self.slug(at).to_owned();
        self.prefix = if several {
            format!("{slug}-")
        } else {
            String::new()
        };
        let mut space = Space {
            entries: start.before.clone(),
            address: match start.answer {
                // The route that started it made the address, to send the person there.
                Answer::Page(_) => ADDRESS_IN,
                _ => ADDRESS_MADE,
            },
            ..Space::default()
        };
        let inputs = start.inputs.clone();
        space.entries.push(self.step(&slug, &slug, &inputs));
        self.out.nodes.insert(slug.clone(), start.code.clone());
        self.out.placed.insert(at);
        let items = vec![vec![format!("${{{slug}.items}}")]];
        space.named.insert(at, json!(items));
        space.sources.insert(at, items);
        let next: Vec<usize> = self.next(at, None);
        let none = BTreeSet::from([at]);
        let scope = self.wf.reach(&next, &none);
        self.fill(&scope, &mut space);
        let ends = self.ends(&scope, &space, at);
        let result = self.finish(&slug, start, &mut space, &ends);
        let about = format!(
            "\"{}\" from n8n, started by its step \"{}\".",
            self.wf.name, self.wf.nodes[at].name
        );
        if json!(space.entries).to_string().contains(ADDRESS_MADE) {
            // What nobody can guess: who has it can answer for the person.
            let made = json!({ "name": "address", "node": "id/uuid@1", "inputs": {} });
            space.entries.insert(0, made);
        }
        self.write(&slug, &about, start.trigger.clone(), space.entries, result);
        for door in &start.doors {
            let own = json!(self.workflow_id(&slug));
            let mut steps = door.steps.as_array().cloned().unwrap_or_default();
            for step in &mut steps {
                if let Some(target) = step.pointer_mut("/inputs/workflow") {
                    *target = own.clone();
                }
            }
            let name = format!("{slug}-{}", door.suffix);
            let (trigger, result) = (door.trigger.clone(), door.result.clone());
            self.write(&name, door.about, Some(trigger), steps, Some(result));
        }
        for (letter, trigger) in ('b'..='z').zip(&start.also) {
            let name = format!("{slug}-again-{letter}");
            let run = json!({ "name": "run", "node": self.workflow_id(&slug), "inputs": {} });
            let about = format!("Another time of the day for \"{}\".", self.wf.name);
            self.write(&name, &about, Some(trigger.clone()), vec![run], None);
        }
    }

    pub(super) fn workflow_id(&self, name: &str) -> String {
        format!("workflows/{}/{name}@1", self.wf.slug)
    }

    pub(super) fn write(
        &mut self,
        name: &str,
        about: &str,
        trigger: Option<Value>,
        steps: Vec<Value>,
        result: Option<Value>,
    ) {
        let mut file = json!({
            "$schema": "../../../../.blok/project-workflow.schema.json",
            "name": format!("{}/{name}", self.wf.slug),
            "version": "1.0.0",
            "description": about
        });
        if let Some(trigger) = trigger {
            file["trigger"] = trigger;
        }
        file["steps"] = Value::Array(steps);
        if let Some(result) = result {
            file["result"] = result;
        }
        self.out.workflows.insert(name.to_owned(), file);
    }

    /// The step that answers, and the workflow's `result`.
    fn finish(
        &mut self,
        slug: &str,
        start: &Start,
        space: &mut Space,
        ends: &[String],
    ) -> Option<Value> {
        match &start.answer {
            Answer::None => None,
            Answer::Items => Some(json!({ "items": ends })),
            Answer::Page(options) => {
                let name = format!("{slug}-closing");
                let mut code = super::pages::closing(options);
                code.about = format!("The last page of \"{slug}\".");
                self.out.nodes.insert(name.clone(), code);
                let answers =
                    json!({ "answers": space.answers, "items": ends, "address": space.address });
                space.entries.push(self.step("closing", &name, &answers));
                None
            }
            Answer::Http(options) => {
                let name = format!("{slug}-answer");
                let args = Vec::new();
                let mut code = Code::new("answer", args, super::js::Js::default());
                code.about = format!("What the caller of \"{slug}\" gets.");
                code.input = Some(vec![("answers", "array"), ("items", "array")]);
                code.others.push(("answer", "object"));
                code.whole_options = Some(options.clone());
                self.out.nodes.insert(name.clone(), code);
                let answers = json!({ "answers": space.answers, "items": ends });
                space.entries.push(self.step("answer", &name, &answers));
                Some(json!({ "$http": "${answer.answer}" }))
            }
        }
    }

    /// The items of the steps nothing comes after, in order.
    fn ends(&self, scope: &BTreeSet<usize>, space: &Space, start: usize) -> Vec<String> {
        let last = |at: &usize| {
            let mut out = self.wf.links.iter().filter(|l| l.from == *at);
            out.all(|l| !scope.contains(&l.to))
        };
        let mut ends: Vec<usize> = scope.iter().copied().filter(last).collect();
        if scope.is_empty() {
            ends.push(start);
        }
        let of = |at: &usize| space.sources.get(at).cloned().unwrap_or_default();
        let mut seen = BTreeSet::new();
        let all = ends.iter().flat_map(of).flatten();
        all.filter(|s| seen.insert(s.clone())).collect()
    }

    pub(super) fn step(&self, name: &str, node: &str, inputs: &Value) -> Value {
        json!({ "name": name, "node": self.id(node), "inputs": inputs })
    }

    /// The nodes after one, through an output or all of them.
    fn next(&self, at: usize, output: Option<usize>) -> Vec<usize> {
        let links = self.wf.links.iter().filter(|l| l.from == at);
        links
            .filter(|l| output.is_none_or(|o| o == l.output))
            .map(|l| l.to)
            .collect()
    }

    // -------------------------------------------------------------- order

    /// Writes the steps of a set of nodes.
    pub(super) fn fill(&mut self, scope: &BTreeSet<usize>, space: &mut Space) {
        let loops = self.loops(scope);
        let mut inside: HashMap<usize, usize> = HashMap::new();
        for one in &loops {
            inside.extend(one.body.iter().map(|n| (*n, one.node)));
        }
        let outside = |inside: &HashMap<usize, usize>| -> BTreeSet<usize> {
            let free = scope.iter().filter(|n| !inside.contains_key(n));
            free.copied().collect()
        };
        let rounds = self.rounds(&outside(&inside), &inside);
        for one in &rounds {
            let body = one.body.iter().filter(|n| **n != one.node);
            inside.extend(body.map(|n| (*n, one.node)));
        }
        for at in self.order(&outside(&inside), &inside) {
            if let Some(one) = rounds.iter().find(|l| l.node == at) {
                self.place_round(one, scope, space, &inside);
                continue;
            }
            self.out.placed.insert(at);
            match loops.iter().find(|l| l.node == at) {
                Some(one) => self.place_loop(one, scope, space, &inside),
                None => self.place(at, space, &inside),
            }
        }
    }

    /// The loops of this level: one inside another waits for its turn.
    fn loops(&self, scope: &BTreeSet<usize>) -> Vec<Loop> {
        let is_loop = |n: &&usize| matches!(self.made[**n].shape, Shape::Loop { .. });
        let all: Vec<Loop> = scope
            .iter()
            .filter(is_loop)
            .map(|n| self.body(*n, scope))
            .collect();
        let within = |l: &Loop| {
            let holds = |o: &Loop| o.node != l.node && o.body.contains(&l.node);
            all.iter()
                .any(|o| holds(o) && !(l.body.contains(&o.node) && l.node < o.node))
        };
        let nested: Vec<bool> = all.iter().map(within).collect();
        let pairs = all.into_iter().zip(nested);
        pairs
            .filter(|(_, nested)| !nested)
            .map(|(l, _)| l)
            .collect()
    }

    fn body(&self, node: usize, scope: &BTreeSet<usize>) -> Loop {
        let place = |name: &str| self.made[node].outputs.iter().position(|o| o == name);
        let outside: BTreeSet<usize> = (0..self.wf.nodes.len())
            .filter(|n| !scope.contains(n) || *n == node)
            .collect();
        let after = self.wf.reach(&self.next(node, place("done")), &outside);
        let mut body = self.wf.reach(&self.next(node, place("loop")), &outside);
        body.retain(|n| !after.contains(n));
        let mut back = self.wf.links.iter().filter(|l| l.to == node);
        Loop {
            node,
            closed: back.any(|l| body.contains(&l.from)),
            body,
        }
    }

    /// Each node after the ones it gets items from and, when it can be, the ones it reads by name.
    /// Of two that are ready, the one of the branch being written comes first, the higher first.
    fn order(&self, scope: &BTreeSet<usize>, inside: &HashMap<usize, usize>) -> Vec<usize> {
        let place = |n: usize| *inside.get(&n).unwrap_or(&n);
        let mut before: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
        for link in self.links() {
            let (from, to) = (place(link.from), place(link.to));
            if from != to && scope.contains(&from) && scope.contains(&to) {
                before.entry(to).or_default().insert(from);
            }
        }
        let read = self.readers(scope, inside);
        let none = BTreeSet::new();
        let mut left: Vec<usize> = scope.iter().copied().collect();
        let height = |n: usize| self.wf.nodes[n].place.1;
        left.sort_by(|a, b| height(*a).total_cmp(&height(*b)));
        let mut order: Vec<usize> = Vec::new();
        while !left.is_empty() {
            let free = |set: &BTreeMap<usize, BTreeSet<usize>>, n: usize| {
                set.get(&n)
                    .unwrap_or(&none)
                    .iter()
                    .all(|b| order.contains(b))
            };
            let ready: Vec<usize> = left.iter().copied().filter(|n| free(&before, *n)).collect();
            let best: Vec<usize> = ready.iter().copied().filter(|n| free(&read, *n)).collect();
            let from = if best.is_empty() { ready } else { best };
            let recent = |n: &usize| {
                let of = before.get(n).unwrap_or(&none);
                order.iter().rposition(|o| of.contains(o))
            };
            let mut pick = from.first().copied().unwrap_or(left[0]);
            for n in from {
                if recent(&n) > recent(&pick) {
                    pick = n;
                }
            }
            order.push(pick);
            left.retain(|n| *n != pick);
        }
        order
    }

    fn readers(
        &self,
        scope: &BTreeSet<usize>,
        inside: &HashMap<usize, usize>,
    ) -> BTreeMap<usize, BTreeSet<usize>> {
        let place = |n: usize| *inside.get(&n).unwrap_or(&n);
        let mut out: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
        for reader in scope.iter().chain(inside.keys()) {
            for name in self.made[*reader].reads() {
                let Some(read) = self.wf.find(&name).map(place) else {
                    continue;
                };
                if read != place(*reader) && scope.contains(&read) {
                    out.entry(place(*reader)).or_default().insert(read);
                }
            }
        }
        out
    }

    // -------------------------------------------------------------- steps

    /// What arrives at a node, a list of sources for each input.
    pub(super) fn arrives(
        &mut self,
        at: usize,
        space: &Space,
        inside: &HashMap<usize, usize>,
    ) -> Vec<Vec<String>> {
        let mut inputs: Vec<Vec<String>> = vec![Vec::new()];
        let links: Vec<Line> = self
            .wf
            .links
            .iter()
            .filter(|l| l.to == at)
            .copied()
            .collect();
        for link in links {
            if inputs.len() <= link.input {
                inputs.resize(link.input + 1, Vec::new());
            }
            // The first of the lines from outside brings what all of them do.
            let from_outside = !space.sources.contains_key(&link.from) || self.cut.contains(&link);
            if from_outside && let Some(given) = space.given.get(&(at, link.input)) {
                if !inputs[link.input].contains(given) {
                    inputs[link.input].push(given.clone());
                }
                continue;
            }
            if self.cut.contains(&link) {
                continue;
            }
            match space.sources.get(&link.from) {
                Some(outputs) => {
                    let found = outputs.get(link.output).cloned().unwrap_or_default();
                    inputs[link.input].extend(found);
                }
                None if inside.get(&link.from).is_some_and(|l| *l != at) => {
                    let from = &self.wf.nodes[link.from].name;
                    let why = format!("it gets items from \"{from}\", in the middle of a loop");
                    self.lack(at, why);
                }
                None if space.in_loop && self.out.placed.contains(&link.from) => {
                    let from = &self.wf.nodes[link.from].name;
                    let why = format!("inside a loop, it gets items from \"{from}\", outside it");
                    self.lack(at, why);
                }
                None => {}
            }
        }
        inputs
    }

    fn lack(&mut self, at: usize, why: String) {
        if !self.made[at].missing.contains(&why) {
            self.made[at].missing.push(why);
        }
    }

    fn place(&mut self, at: usize, space: &mut Space, inside: &HashMap<usize, usize>) {
        let inputs = self.arrives(at, space, inside);
        self.put(at, inputs, space);
    }

    /// Writes a node's steps, which get these items.
    pub(super) fn put(&mut self, at: usize, mut inputs: Vec<Vec<String>>, space: &mut Space) {
        let slug = self.slug(at).to_owned();
        let shape = self.made[at].shape.clone();
        let outputs = self.made[at].outputs.clone();
        match shape {
            Shape::Skip | Shape::Loop { .. } => {
                let first = inputs.swap_remove(0);
                space.named.insert(at, json!([first]));
                space.sources.insert(at, vec![first]);
                return;
            }
            Shape::Step(code) => {
                let given = self.inputs(&code, &inputs, space);
                space.entries.push(self.step(&slug, &slug, &given));
                if code.make == "respond" {
                    if space.in_loop {
                        self.lack(at, "it answers the caller inside a loop".to_owned());
                    }
                    space.answers.push(format!("${{{slug}.answer}}"));
                }
            }
            Shape::Wait(code) => {
                let given = self.inputs(&code, &inputs, space);
                space.entries.push(self.step(&slug, &slug, &given));
                space.entries.push(json!({ "conditions": [{
                    "if": format!("${{{slug}.items.0}} != null"),
                    "steps": [{ "wait": { "until": format!("${{{slug}.until}}") } }]
                }] }));
            }
            Shape::Page { ask, .. } => {
                let given = self.inputs(&ask, &inputs, space);
                let all: Vec<&String> = inputs.iter().flatten().collect();
                self.ask(&slug, &given, &json!(all), space);
            }
            Shape::Service { prepare, call, .. } => {
                let given = self.inputs(&prepare, &inputs, space);
                let name = format!("{slug}-in");
                space.entries.push(self.step(&name, &name, &given));
                let query = self.made[at].query.is_some();
                let call = self.follow(&slug, call, &given);
                self.call(&slug, &call, query, space);
            }
            Shape::Chain { prepare, links } => {
                let given = self.inputs(&prepare, &inputs, space);
                let mut before = format!("{slug}-in");
                space.entries.push(self.step(&before, &before, &given));
                for (n, link) in links.iter().enumerate() {
                    let name = format!("{slug}-{}", link.name);
                    let query = link.call.node.starts_with("db/");
                    let step = self.call_step(&name, &before, &slug, &link.call, query);
                    let given = json!({ "results": format!("${{{name}}}"), "sent": format!("${{{before}}}") });
                    space.entries.push(step);
                    before = link_name(&slug, link, n + 1 == links.len());
                    space.entries.push(self.step(&before, &before, &given));
                }
            }
        }
        let of = |name: &String| vec![format!("${{{slug}.{name}}}")];
        let sources: Vec<Vec<String>> = outputs.iter().map(of).collect();
        space.named.insert(at, json!(sources));
        space.sources.insert(at, sources);
    }

    /// The step that says what the run asks, the wait, and the step that reads what came.
    fn ask(&self, slug: &str, given: &Value, arrived: &Value, space: &mut Space) {
        let (name, came) = (format!("{slug}-in"), format!("{slug}-came"));
        let of = |field: &str| format!("${{{name}.{field}}}");
        let hear = |said: Value| {
            self.step(
                slug,
                slug,
                &json!({ "asked": format!("${{{name}}}"), "said": said, "items": arrived }),
            )
        };
        space.entries.push(self.step(&name, &name, given));
        space.entries.push(json!({
            "conditions": [
                { "if": format!("{} != null", of("event")), "steps": [
                    { "name": came, "wait": { "event": of("event"), "timeout": of("timeout"), "onTimeout": "continue" } },
                    hear(json!(format!("${{{came}}}")))
                ] },
                { "else": [hear(json!({}))] }
            ]
        }));
    }

    /// The step that calls the service, and the one that reads what it gave.
    fn call(&self, slug: &str, call: &Call, query: bool, space: &mut Space) {
        let name = format!("{slug}-call");
        let mut step = self.call_step(&name, &format!("{slug}-in"), slug, call, query);
        let mut given = json!({
            "results": format!("${{{name}}}"), "sent": format!("${{{slug}-in}}")
        });
        // The items after one that failed are tried too.
        if call.catches {
            let errors = format!("{}_errors", slug.replace('-', "_"));
            step["catch"] = json!({ "as": errors, "items": true });
            given["errors"] = json!(format!("${{{errors}}}"));
        }
        space.entries.push(step);
        space.entries.push(self.step(slug, slug, &given));
    }

    /// One call for each item of the step `before`.
    fn call_step(&self, name: &str, before: &str, slug: &str, call: &Call, query: bool) -> Value {
        let mut fields = serde_json::Map::new();
        if query {
            fields.insert(
                "query".to_owned(),
                json!(format!("{}/{slug}", self.wf.slug)),
            );
        }
        for field in &call.fields {
            // The parameters of a query go together: `params.id` is `params: { id }`.
            if let Some(name) = field.strip_prefix("params.") {
                let params = fields.entry("params").or_insert_with(|| json!({}));
                params[name] = json!(format!("${{item.{name}}}"));
            } else {
                fields.insert(field.clone(), json!(format!("${{item.{field}}}")));
            }
        }
        fields.extend(call.same.clone());
        let mut step = json!({
            "name": name, "node": call.node,
            "each": format!("${{{before}.items}}"), "inputs": fields
        });
        if !call.connect.is_empty() {
            let all: serde_json::Map<String, Value> = call
                .connect
                .iter()
                .map(|(handle, name)| (handle.clone(), json!(name)))
                .collect();
            step["connect"] = Value::Object(all);
        }
        // An error that goes on is not tried again first, unless the node asked for it.
        if let Some(retries) = call.retries.or(call.catches.then_some(0)) {
            step["retries"] = json!(retries);
        }
        step
    }

    pub(super) fn inputs(&self, code: &Code, inputs: &[Vec<String>], space: &mut Space) -> Value {
        let mut given = if code.many_inputs {
            let wide = json!(inputs);
            json!({ "inputs": wide })
        } else {
            let all: Vec<&String> = inputs.iter().flatten().collect();
            json!({ "items": all })
        };
        let mut nodes = serde_json::Map::new();
        for name in &code.js.steps {
            if let Some(value) = self.wf.find(name).and_then(|n| self.named(n, space)) {
                nodes.insert(name.clone(), value);
            }
        }
        if !nodes.is_empty() {
            given["nodes"] = Value::Object(nodes);
        }
        if !code.js.env.is_empty() {
            let of = |name: &String| (name.clone(), json!(format!("${{env.{name}}}")));
            let all: serde_json::Map<String, Value> = code.js.env.iter().map(of).collect();
            given["env"] = Value::Object(all);
        }
        let filled = code.make == "tool" || code.js.scope.contains("$fromAI");
        if let Some(ai) = space.ai.as_ref().filter(|_| filled) {
            given["ai"] = ai.clone();
        }
        if space.in_loop && code.js.scope.contains("$runIndex") {
            given["run"] = json!("${request.body.run}");
        }
        if code.wants_address() {
            given["address"] = json!(space.address);
        }
        given
    }

    /// How a step of this file reads another by its name; none when it did not run before it.
    pub(super) fn named(&self, node: usize, space: &mut Space) -> Option<Value> {
        if let Some(value) = space.named.get(&node) {
            return Some(value.clone());
        }
        if !space.in_loop || !self.out.placed.contains(&node) {
            return None;
        }
        space.needs.insert(node);
        Some(json!(format!(
            "${{request.body.nodes.{}}}",
            self.slug(node)
        )))
    }

    // -------------------------------------------------------------- loops

    fn place_loop(
        &mut self,
        one: &Loop,
        scope: &BTreeSet<usize>,
        space: &mut Space,
        inside: &HashMap<usize, usize>,
    ) {
        let slug = self.slug(one.node).to_owned();
        let mut inputs = self.arrives(one.node, space, inside);
        // What comes back from the body is not an input here: the batches do that.
        let arrived = inputs.swap_remove(0);
        let file = format!("{}{slug}", self.prefix);
        let read = self.read_outside(one, scope);
        let needs = self.loop_file(one, &file, &read);
        let batches = format!("{slug}-batches");
        let given = json!({ "items": arrived });
        space.entries.push(self.step(&batches, &batches, &given));
        let mut nodes = serde_json::Map::new();
        for need in needs {
            if let Some(value) = self.named(need, space) {
                nodes.insert(self.slug(need).to_owned(), value);
            }
        }
        let mut inputs = json!({ "items": "${item.items}" });
        let body = self.out.workflows.get(&file).map(Value::to_string);
        if body.is_some_and(|b| b.contains("${request.body.run}")) {
            inputs["run"] = json!("${item.run}");
        }
        self.pass_address(&file, &mut inputs, space);
        if !nodes.is_empty() {
            inputs["nodes"] = Value::Object(nodes);
        }
        let mut turns = json!({
            "name": format!("{slug}-each"), "node": self.workflow_id(&file),
            "each": format!("${{{batches}.batches}}"), "inputs": inputs
        });
        if self.waits(one) {
            // A batch that waits lets the next one start: `until` runs them one after the other.
            turns["until"] = json!(format!("${{{slug}-each.last}} == true"));
        }
        space.entries.push(turns);
        let given = json!({ "results": format!("${{{slug}-each}}") });
        space.entries.push(self.step(&slug, &slug, &given));
        self.loop_handlers(one, &batches, &slug, &read);
        for node in &read {
            let value = json!(format!("${{{slug}.nodes.{}}}", self.slug(*node)));
            space.named.insert(*node, value);
        }
        let items = vec![format!("${{{slug}.items}}")];
        let of = |name: &String| {
            if name == "done" {
                items.clone()
            } else {
                Vec::new()
            }
        };
        let sources: Vec<Vec<String>> = self.made[one.node].outputs.iter().map(of).collect();
        space.named.insert(one.node, json!(sources));
        space.sources.insert(one.node, sources);
    }

    /// Gives a loop's file the run's address, when something in it reads it.
    pub(super) fn pass_address(&self, file: &str, inputs: &mut Value, space: &Space) {
        let body = self.out.workflows.get(file).map(Value::to_string);
        if body.is_some_and(|b| b.contains(ADDRESS_IN)) {
            inputs["address"] = json!(space.address);
        }
    }

    /// Whether a batch of the loop sleeps in the middle.
    fn waits(&self, one: &Loop) -> bool {
        let sleeps = |n: &usize| matches!(self.made[*n].shape, Shape::Wait(_) | Shape::Page { .. });
        one.body.iter().any(sleeps)
    }

    /// The nodes of the body somebody outside it reads by name.
    pub(super) fn read_outside(&self, one: &Loop, scope: &BTreeSet<usize>) -> BTreeSet<usize> {
        let outside = scope
            .iter()
            .filter(|n| !one.body.contains(n) && **n != one.node);
        outside
            .flat_map(|n| self.made[*n].reads())
            .filter_map(|name| self.wf.find(&name))
            .filter(|n| one.body.contains(n))
            .collect()
    }

    fn loop_handlers(&mut self, one: &Loop, batches: &str, slug: &str, read: &BTreeSet<usize>) {
        let node = &self.wf.nodes[one.node];
        let size = match &self.made[one.node].shape {
            Shape::Loop { size } => size.clone(),
            _ => "1".to_owned(),
        };
        let mut args = vec![Arg::Plain(size)];
        if !one.closed {
            args.push(Arg::Plain("true".to_owned()));
        }
        let name = super::js::literal(&node.name);
        let mut first = Code::new("batches", args, super::js::Js::default());
        first.about = format!("The batches of \"{}\".", node.name);
        first.option("name", name.clone());
        first.others.push(("batches", "array"));
        let mut last = Code::new("collected", Vec::new(), super::js::Js::default());
        last.about = format!("What \"{}\" gives once every batch ended.", node.name);
        last.input = Some(vec![("results", "array")]);
        last.option("name", name);
        let names: Vec<&str> = read.iter().map(|n| self.slug(*n)).collect();
        if !names.is_empty() {
            last.option("nodes", json!(names).to_string());
        }
        last.outputs = vec!["items".to_owned()];
        last.others.push(("nodes", "object"));
        self.out.nodes.insert(batches.to_owned(), first);
        self.out.nodes.insert(slug.to_owned(), last);
        if !one.closed {
            self.made[one.node].review.push(
                "its loop never comes back, so n8n runs the first batch alone, and so does this"
                    .to_owned(),
            );
        }
    }

    /// The workflow that runs one batch. Gives the nodes it reads from the file around it.
    fn loop_file(&mut self, one: &Loop, file: &str, read: &BTreeSet<usize>) -> BTreeSet<usize> {
        let mut space = Space {
            in_loop: true,
            address: ADDRESS_IN,
            ..Space::default()
        };
        let batch = "${request.body.items}".to_owned();
        let of = |name: &String| {
            if name == "loop" {
                vec![batch.clone()]
            } else {
                Vec::new()
            }
        };
        let sources: Vec<Vec<String>> = self.made[one.node].outputs.iter().map(of).collect();
        space.named.insert(one.node, json!(sources));
        space.sources.insert(one.node, sources);
        self.fill(&one.body, &mut space);
        let mut back = Vec::new();
        for link in self.wf.links.iter().filter(|l| l.to == one.node) {
            if let Some(outputs) = space
                .sources
                .get(&link.from)
                .filter(|_| link.from != one.node)
            {
                back.extend(outputs.get(link.output).cloned().unwrap_or_default());
            }
        }
        let mut nodes = serde_json::Map::new();
        for node in read {
            if let Some(value) = space.named.get(node) {
                nodes.insert(self.slug(*node).to_owned(), value.clone());
            }
        }
        let mut result = json!({ "items": back, "nodes": nodes });
        if self.waits(one) {
            result["last"] = json!(false);
        }
        let about = format!(
            "One batch of \"{}\", a loop of \"{}\" from n8n.",
            self.wf.nodes[one.node].name, self.wf.name
        );
        if space.entries.is_empty() {
            let pass =
                json!({ "name": "batch", "node": "data/map@1", "inputs": { "value": batch } });
            space.entries.push(pass);
        }
        self.write(file, &about, None, space.entries, Some(result));
        space.needs
    }
}
