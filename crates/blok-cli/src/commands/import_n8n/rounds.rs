//! A loop drawn with arrows: a line that goes back to an earlier step. Its steps become a workflow
//! that does one turn, and a step runs it until a turn sends nothing back.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Value, json};

use super::flow::{ADDRESS_IN, Flow, Loop, Space};
use super::js::{Js, literal};
use super::made::{Arg, Code};

/// A loop that still sends items back after these many turns stops the run, saying so.
const MOST_TURNS: usize = 1000;

impl Flow<'_> {
    /// The loops of this level that are drawn with arrows, each with the step its turns start at.
    pub(super) fn rounds(
        &mut self,
        scope: &BTreeSet<usize>,
        inside: &HashMap<usize, usize>,
    ) -> Vec<Loop> {
        let place = |n: usize| *inside.get(&n).unwrap_or(&n);
        let mut next: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
        for link in self.links() {
            let (from, to) = (place(link.from), place(link.to));
            let own = from == to && link.from != link.to;
            if scope.contains(&from) && scope.contains(&to) && !own {
                next.entry(from).or_default().insert(to);
            }
        }
        let after: BTreeMap<usize, BTreeSet<usize>> =
            scope.iter().map(|n| (*n, after(*n, &next))).collect();
        let mut seen: BTreeSet<usize> = BTreeSet::new();
        let mut rounds = Vec::new();
        for at in scope {
            if !after[at].contains(at) || seen.contains(at) {
                continue;
            }
            let circle = after[at].iter().filter(|n| after[*n].contains(at));
            let circle: BTreeSet<usize> = circle.copied().collect();
            seen.extend(&circle);
            let node = self.head(&circle, &place);
            let held = inside.iter().filter(|(_, of)| circle.contains(of));
            let mut body: BTreeSet<usize> = held.map(|(n, _)| *n).collect();
            body.extend(&circle);
            let closed = true;
            rounds.push(Loop { node, body, closed });
        }
        for one in &rounds {
            let back = |l: &&super::export::Link| l.to == one.node && one.body.contains(&l.from);
            let of_loop = |l: &super::export::Link| inside.get(&l.from) == Some(&one.node);
            let back: Vec<_> = self.links().filter(back).copied().collect();
            self.cut.extend(back.into_iter().filter(|l| !of_loop(l)));
        }
        rounds
    }

    /// Where a loop is entered from the steps before it; of several, the one furthest left.
    fn head(&self, circle: &BTreeSet<usize>, place: &dyn Fn(usize) -> usize) -> usize {
        let entered = |n: &&usize| {
            let mut to = self.links().filter(|l| l.to == **n);
            to.any(|l| !circle.contains(&place(l.from)))
        };
        let left = |a: &&usize, b: &&usize| {
            let of = |n: usize| self.wf.nodes[n].place.0;
            of(**a).total_cmp(&of(**b))
        };
        let found = circle.iter().filter(entered).min_by(left);
        found
            .or_else(|| circle.iter().min_by(left))
            .map_or(0, |n| *n)
    }

    pub(super) fn place_round(
        &mut self,
        one: &Loop,
        scope: &BTreeSet<usize>,
        space: &mut Space,
        inside: &HashMap<usize, usize>,
    ) {
        let slug = self.slug(one.node).to_owned();
        let named = |part: &str| format!("{slug}-{part}");
        let (turns, each, ended) = (named("turns"), named("loop"), named("ended"));
        let arrive = self.enter(one, space, inside);
        let first: serde_json::Map<String, Value> = arrive
            .values()
            .map(|(key, from)| (key.clone(), json!(from)))
            .collect();
        let ways: BTreeMap<(usize, usize), String> =
            arrive.into_iter().map(|(at, (key, _))| (at, key)).collect();
        let read = self.read_outside(one, scope);
        let left = self.left(one);
        let file = format!("{}{each}", self.prefix);
        let needs = self.round_file(one, &file, &ways, &left, &read);

        space
            .entries
            .push(self.step(&turns, &turns, &json!({ "in": first })));
        let mut inputs = json!({
            "first": format!("${{{turns}.in}}"), "before": format!("${{{each}}}")
        });
        let body = self.out.workflows.get(&file).map(Value::to_string);
        if body.is_some_and(|b| b.contains("${request.body.run}")) {
            inputs["run"] = json!("${item}");
        }
        self.pass_address(&file, &mut inputs, space);
        let mut nodes = serde_json::Map::new();
        for need in needs {
            if let Some(value) = self.named(need, space) {
                nodes.insert(self.slug(need).to_owned(), value);
            }
        }
        if !nodes.is_empty() {
            inputs["nodes"] = Value::Object(nodes);
        }
        space.entries.push(json!({
            "name": each, "node": self.workflow_id(&file), "each": format!("${{{turns}.turns}}"),
            "until": format!("${{{each}.more}} == false"), "inputs": inputs
        }));
        let results = json!({ "results": format!("${{{each}}}") });
        space.entries.push(self.step(&ended, &ended, &results));
        self.round_handlers(one, [turns, ended.clone()], &left, &read);
        for at in &one.body {
            let outputs = self.made[*at].outputs.len().max(1);
            let of = |output: usize| match left.get(&(*at, output)) {
                Some(key) => vec![format!("${{{ended}.outs.{key}}}")],
                None => Vec::new(),
            };
            space.sources.insert(*at, (0..outputs).map(of).collect());
            if read.contains(at) {
                let value = json!(format!("${{{ended}.nodes.{}}}", self.slug(*at)));
                space.named.insert(*at, value);
            }
        }
        self.say_turns(one);
    }

    /// What the first turn gets from the steps before the loop, by node and input: the name it
    /// travels under and where it comes from. The loop's first step always has a place, for what
    /// a turn sends back.
    fn enter(
        &mut self,
        one: &Loop,
        space: &Space,
        inside: &HashMap<usize, usize>,
    ) -> BTreeMap<(usize, usize), (String, Vec<String>)> {
        let mut found = BTreeMap::new();
        let key = |at: usize, input: usize| match input {
            0 => self.slug(at).to_owned(),
            _ => format!("{}-{input}", self.slug(at)),
        };
        for link in &self.wf.links {
            let back = self.cut.contains(link) && link.to == one.node;
            if one.body.contains(&link.to) && (back || !one.body.contains(&link.from)) {
                let way = (link.to, link.input);
                found.insert(way, (key(link.to, link.input), Vec::new()));
            }
        }
        let nodes: BTreeSet<usize> = found.keys().map(|(at, _)| *at).collect();
        for at in nodes {
            for (input, from) in self.arrives(at, space, inside).into_iter().enumerate() {
                if let Some((_, sources)) = found.get_mut(&(at, input)) {
                    *sources = from;
                }
            }
        }
        found
    }

    /// The outputs that leave the loop, or that nothing comes after, by the name they travel under.
    fn left(&self, one: &Loop) -> BTreeMap<(usize, usize), String> {
        let mut left = BTreeMap::new();
        for at in &one.body {
            let mut last = true;
            for link in self.wf.links.iter().filter(|l| l.from == *at) {
                last = false;
                if !one.body.contains(&link.to) {
                    left.insert((*at, link.output), String::new());
                }
            }
            if last {
                left.insert((*at, 0), String::new());
            }
        }
        for ((at, output), key) in &mut left {
            *key = match output {
                0 => self.slug(*at).to_owned(),
                _ => format!("{}-{output}", self.slug(*at)),
            };
        }
        left
    }

    /// The workflow that does one turn. Gives the nodes it reads from the file around it.
    fn round_file(
        &mut self,
        one: &Loop,
        file: &str,
        ways: &BTreeMap<(usize, usize), String>,
        left: &BTreeMap<(usize, usize), String>,
        read: &BTreeSet<usize>,
    ) -> BTreeSet<usize> {
        let slug = self.slug(one.node).to_owned();
        let (take, turn) = (format!("{slug}-take"), format!("{slug}-turn"));
        let given = ways
            .iter()
            .map(|(way, key)| (*way, format!("${{{take}.in.{key}}}")));
        let mut space = Space {
            in_loop: true,
            address: ADDRESS_IN,
            given: given.collect(),
            ..Space::default()
        };
        let body = |field: &str| format!("${{request.body.{field}}}");
        let inputs = json!({ "first": body("first"), "before": body("before") });
        space.entries.push(self.step(&take, &take, &inputs));
        self.fill(&one.body, &mut space);
        let mut again: BTreeMap<&String, Vec<String>> =
            ways.values().map(|key| (key, Vec::new())).collect();
        for link in self.cut.iter().filter(|l| l.to == one.node) {
            let key = &ways[&(link.to, link.input)];
            let from = space
                .sources
                .get(&link.from)
                .and_then(|o| o.get(link.output));
            again
                .entry(key)
                .or_default()
                .extend(from.cloned().unwrap_or_default());
        }
        space
            .entries
            .push(self.step(&turn, &turn, &json!({ "in": again })));
        let of = |((at, output), key): (&(usize, usize), &String)| {
            let from = space.sources.get(at).and_then(|o| o.get(*output));
            (key.clone(), json!(from.cloned().unwrap_or_default()))
        };
        let outs: serde_json::Map<String, Value> = left.iter().map(of).collect();
        let mut nodes = serde_json::Map::new();
        for node in read {
            if let Some(value) = space.named.get(node) {
                nodes.insert(self.slug(*node).to_owned(), value.clone());
            }
        }
        let result = json!({
            "more": format!("${{{turn}.more}}"), "in": format!("${{{turn}.in}}"),
            "outs": outs, "nodes": nodes
        });
        let about = format!(
            "One turn of the loop at \"{}\", of \"{}\" from n8n.",
            self.wf.nodes[one.node].name, self.wf.name
        );
        self.write(file, &about, None, space.entries, Some(result));
        space.needs
    }

    fn round_handlers(
        &mut self,
        one: &Loop,
        [turns, ended]: [String; 2],
        left: &BTreeMap<(usize, usize), String>,
        read: &BTreeSet<usize>,
    ) {
        let name = self.wf.nodes[one.node].name.clone();
        let slug = self.slug(one.node);
        let code = |make, about: String, input: &[(&'static str, &'static str)]| {
            let mut code = Code::new(make, Vec::new(), Js::default());
            code.about = about;
            code.input = Some(input.to_vec());
            code
        };
        let about = format!("The turns the loop at \"{name}\" may take.");
        let mut first = code("turns", about, &[("in", "object")]);
        first.args = vec![Arg::Plain(MOST_TURNS.to_string())];
        first.others = vec![("turns", "array"), ("in", "object")];
        let about = format!("What this turn of the loop at \"{name}\" starts with.");
        let mut take = code("taken", about, &[("first", "object"), ("before", "any")]);
        take.others = vec![("in", "object")];
        let about = format!("What this turn of the loop at \"{name}\" sends back.");
        let mut turn = code("turn", about, &[("in", "object")]);
        turn.others = vec![("in", "object"), ("more", "boolean")];
        let about = format!("What the loop at \"{name}\" gave, once it ended.");
        let mut last = code("ended", about, &[("results", "array")]);
        last.others = vec![("outs", "object"), ("nodes", "object")];
        last.errors.push("stopped");
        let keys: Vec<&String> = left.values().collect();
        let nodes: Vec<&str> = read.iter().map(|n| self.slug(*n)).collect();
        last.option("outs", json!(keys).to_string());
        last.option("nodes", json!(nodes).to_string());
        let (take_name, turn_name) = (format!("{slug}-take"), format!("{slug}-turn"));
        for code in [&mut first, &mut take, &mut turn, &mut last] {
            code.option("name", literal(&name));
        }
        let all = [
            (turns, first),
            (take_name, take),
            (turn_name, turn),
            (ended, last),
        ];
        self.out.nodes.extend(all);
    }

    /// Where the original may do it otherwise: it runs what comes after for each turn that gives
    /// it something, here it runs once.
    fn say_turns(&mut self, one: &Loop) {
        let name = &self.wf.nodes[one.node].name;
        let note = format!(
            "The lines that go back to \"{name}\" became the workflow \"{}{}-loop\", one run for each turn, at most {MOST_TURNS}. The steps after the loop run once, when it ends, with the items of all its turns; n8n runs them once for each turn that sends them something.",
            self.prefix,
            self.slug(one.node)
        );
        self.out.notes.push(note);
    }
}

/// The nodes that come after one, itself when some line leads back to it.
fn after(at: usize, next: &BTreeMap<usize, BTreeSet<usize>>) -> BTreeSet<usize> {
    let mut seen = BTreeSet::new();
    let mut open = vec![at];
    while let Some(one) = open.pop() {
        for to in next.get(&one).into_iter().flatten() {
            if seen.insert(*to) {
                open.push(*to);
            }
        }
    }
    seen
}
