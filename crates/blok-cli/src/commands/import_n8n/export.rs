//! An exported workflow as a graph: its nodes, the links between them and the AI parts that hang
//! from a node. Only the fields n8n documents for its export are read.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::Value;

/// A node of the exported workflow.
#[derive(Debug, Clone, Default)]
#[allow(clippy::struct_excessive_bools)] // the switches n8n keeps on a node
pub(super) struct Node {
    pub name: String,
    /// The name of its steps and files here.
    pub slug: String,
    /// The type without its package: `httpRequest`.
    pub kind: String,
    pub package: String,
    pub version: f64,
    pub params: Value,
    pub place: (f64, f64),
    pub disabled: bool,
    pub once: bool,
    pub always: bool,
    /// How many times a failed call is tried again.
    pub retries: Option<u64>,
    pub on_error: OnError,
    /// The credentials it uses: the n8n type and the name its author gave.
    pub credentials: Vec<(String, String)>,
    /// What n8n put in the address of its webhook.
    pub hook: String,
    /// It is not in the original.
    pub added: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum OnError {
    #[default]
    Stop,
    /// The error goes on as an item.
    Continue,
    /// The error leaves through an output of its own.
    Output,
}

/// `from`'s output goes to `to`'s input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Link {
    pub from: usize,
    pub output: usize,
    pub to: usize,
    pub input: usize,
}

/// A model, a memory or a tool, which hangs from the node that uses it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Part {
    pub node: usize,
    pub of: usize,
    /// `ai_languageModel`, `ai_memory`, `ai_tool`, ...
    pub role: String,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Workflow {
    pub name: String,
    pub slug: String,
    pub id: String,
    pub zone: Option<String>,
    /// n8n's id of the workflow that heard of this one's failures.
    pub errors_to: Option<String>,
    /// The groups of this import whose failures this one hears of.
    pub hears: Vec<String>,
    pub nodes: Vec<Node>,
    pub links: Vec<Link>,
    pub parts: Vec<Part>,
}

const TRIGGERS: &[&str] = &["webhook", "start", "cron", "interval", "emailReadImap"];

impl Node {
    pub(super) fn param(&self, path: &str) -> &Value {
        at(&self.params, path)
    }

    pub(super) fn word(&self, path: &str) -> &str {
        self.param(path).as_str().unwrap_or("")
    }

    pub(super) fn is_on(&self, path: &str) -> bool {
        self.param(path) == &Value::Bool(true)
    }

    pub(super) fn is_trigger(&self) -> bool {
        let kind = self.kind.as_str();
        kind.ends_with("Trigger") || TRIGGERS.contains(&kind)
    }
}

/// The value at a dotted path, or null.
pub(super) fn at<'a>(value: &'a Value, path: &str) -> &'a Value {
    path.split('.').fold(value, |v, key| &v[key])
}

/// Lower case letters, digits and `-`, never empty and never starting with a digit.
pub(super) fn slug(name: &str, otherwise: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        let c = plain(c).to_ascii_lowercase();
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.truncate(40);
    let out = out.trim_matches('-');
    match out.chars().next() {
        None => otherwise.to_owned(),
        Some(c) if c.is_ascii_digit() => format!("{otherwise}-{out}"),
        Some(_) => out.to_owned(),
    }
}

/// A letter without its accent, for the ones Latin languages use.
fn plain(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ã' | 'ä' | 'Á' | 'À' | 'Â' | 'Ã' | 'Ä' => 'a',
        'é' | 'è' | 'ê' | 'ë' | 'É' | 'È' | 'Ê' | 'Ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' | 'Í' | 'Ì' | 'Î' | 'Ï' => 'i',
        'ó' | 'ò' | 'ô' | 'õ' | 'ö' | 'Ó' | 'Ò' | 'Ô' | 'Õ' | 'Ö' => 'o',
        'ú' | 'ù' | 'û' | 'ü' | 'Ú' | 'Ù' | 'Û' | 'Ü' => 'u',
        'ç' | 'Ç' => 'c',
        'ñ' | 'Ñ' => 'n',
        other => other,
    }
}

/// `base`, or `base-2`, `base-3`, ... when it is taken.
pub(super) fn free(base: &str, taken: &mut BTreeSet<String>) -> String {
    let mut name = base.to_owned();
    let mut n = 2;
    while !taken.insert(name.clone()) {
        name = format!("{base}-{n}");
        n += 1;
    }
    name
}

/// Names the workflow language keeps for itself.
const RESERVED: &[&str] = &[
    "request", "env", "prev", "item", "error", "auth", "access", "answer", "lib", "address",
];

/// Reads an exported workflow: the file itself, or what holds it under `workflow`.
pub(super) fn read(file: &Value, file_name: &str) -> Result<Workflow, String> {
    let root = if file["nodes"].is_array() {
        file
    } else {
        &file["workflow"]
    };
    let list = root["nodes"]
        .as_array()
        .ok_or("this is not a workflow exported by n8n: it has no \"nodes\" list")?;
    let name = root["name"].as_str().unwrap_or(file_name).trim();
    let mut taken: BTreeSet<String> = RESERVED.iter().map(|s| (*s).to_owned()).collect();
    let nodes: Vec<Node> = list
        .iter()
        .filter(|n| n["name"].is_string() && !is_note(n))
        .map(|n| node(n, &mut taken))
        .collect();
    let (links, parts) = connections(&root["connections"], &nodes);
    let mut workflow = Workflow {
        name: name.to_owned(),
        slug: slug(name, "workflow"),
        id: root["id"].as_str().unwrap_or_default().to_owned(),
        zone: zone(&root["settings"]["timezone"]),
        errors_to: root["settings"]["errorWorkflow"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned),
        hears: Vec::new(),
        nodes,
        links,
        parts,
    };
    workflow.give_a_start();
    Ok(workflow)
}

/// A position in a list, as the file writes it.
pub(super) fn place(value: &Value) -> usize {
    value
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(0)
}

fn zone(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|z| !z.is_empty() && *z != "DEFAULT")
        .map(str::to_owned)
}

fn is_note(node: &Value) -> bool {
    node["type"]
        .as_str()
        .is_some_and(|t| t.ends_with(".stickyNote"))
}

fn node(value: &Value, taken: &mut BTreeSet<String>) -> Node {
    let name = value["name"].as_str().unwrap_or_default().to_owned();
    let full = value["type"].as_str().unwrap_or_default();
    let (package, kind) = full.rsplit_once('.').unwrap_or(("", full));
    let on = |key: &str| value[key] == Value::Bool(true);
    let on_error = match value["onError"].as_str() {
        Some("continueErrorOutput") => OnError::Output,
        Some("continueRegularOutput") => OnError::Continue,
        _ if on("continueOnFail") => OnError::Continue,
        _ => OnError::Stop,
    };
    let mut named = slug(&name, "step");
    // The steps a service or a loop needs around its own take these endings.
    if [
        "-in", "-call", "-batches", "-each", "-again", "-answer", "-key", "-first", "-upload",
        "-post",
    ]
    .iter()
    .any(|end| named.ends_with(end))
    {
        named.push_str("-step");
    }
    Node {
        slug: free(&named, taken),
        name,
        kind: kind.to_owned(),
        package: package.to_owned(),
        version: value["typeVersion"].as_f64().unwrap_or(1.0),
        params: value["parameters"].clone(),
        place: (
            value["position"][0].as_f64().unwrap_or(0.0),
            value["position"][1].as_f64().unwrap_or(0.0),
        ),
        disabled: on("disabled"),
        once: on("executeOnce"),
        always: on("alwaysOutputData"),
        retries: on("retryOnFail")
            .then(|| value["maxTries"].as_u64().unwrap_or(3).clamp(1, 10) - 1),
        on_error,
        credentials: credentials(&value["credentials"]),
        hook: slug(value["webhookId"].as_str().unwrap_or(""), ""),
        added: false,
    }
}

fn credentials(value: &Value) -> Vec<(String, String)> {
    let Some(all) = value.as_object() else {
        return Vec::new();
    };
    all.iter()
        .map(|(kind, one)| {
            let name = one["name"].as_str().or_else(|| one.as_str());
            (kind.clone(), name.unwrap_or(kind).to_owned())
        })
        .collect()
}

fn connections(value: &Value, nodes: &[Node]) -> (Vec<Link>, Vec<Part>) {
    let by_name: HashMap<&str, usize> = nodes
        .iter()
        .enumerate()
        .map(|(at, n)| (n.name.as_str(), at))
        .collect();
    let (mut links, mut parts) = (Vec::new(), Vec::new());
    let empty = serde_json::Map::new();
    for (name, kinds) in value.as_object().unwrap_or(&empty) {
        let Some(&from) = by_name.get(name.as_str()) else {
            continue;
        };
        for (role, outputs) in kinds.as_object().unwrap_or(&empty) {
            for (output, target) in targets(outputs) {
                let Some(&to) = target["node"].as_str().and_then(|n| by_name.get(n)) else {
                    continue;
                };
                if role == "main" {
                    let input = place(&target["index"]);
                    links.push(Link {
                        from,
                        output,
                        to,
                        input,
                    });
                } else {
                    parts.push(Part {
                        node: from,
                        of: to,
                        role: role.clone(),
                    });
                }
            }
        }
    }
    links.sort_unstable();
    links.dedup();
    (links, parts)
}

fn targets(outputs: &Value) -> impl Iterator<Item = (usize, &Value)> {
    outputs
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .flat_map(|(at, list)| {
            let list = list.as_array().into_iter().flatten();
            list.map(move |t| (at, t))
        })
}

impl Workflow {
    /// It starts when another calls it, at the start a person's run would have.
    pub(super) fn is_called(&mut self) {
        const CALLED: &str = "executeWorkflowTrigger";
        if self.nodes.iter().any(|n| n.kind == CALLED && !n.disabled) {
            return;
        }
        let by_hand = |n: &&mut Node| matches!(n.kind.as_str(), "manualTrigger" | "start");
        if let Some(start) = self.nodes.iter_mut().find(by_hand) {
            CALLED.clone_into(&mut start.kind);
        }
    }

    /// A workflow with no trigger starts at the nodes nothing leads to, when a person runs it.
    fn give_a_start(&mut self) {
        if self.nodes.iter().any(|n| n.is_trigger() && !n.disabled) {
            return;
        }
        let part: BTreeSet<usize> = self.parts.iter().map(|p| p.node).collect();
        let first: Vec<usize> = (0..self.nodes.len())
            .filter(|at| !part.contains(at) && !self.links.iter().any(|l| l.to == *at))
            .collect();
        let from = self.nodes.len();
        self.nodes.push(Node {
            name: "Start".to_owned(),
            slug: "started".to_owned(),
            kind: "manualTrigger".to_owned(),
            added: true,
            ..Node::default()
        });
        self.links.extend(first.into_iter().map(|to| Link {
            from,
            output: 0,
            to,
            input: 0,
        }));
    }

    pub(super) fn find(&self, name: &str) -> Option<usize> {
        self.nodes.iter().position(|n| n.name == name)
    }

    /// Every node a run that leaves `from` can reach, without going through `closed`.
    pub(super) fn reach(&self, from: &[usize], closed: &BTreeSet<usize>) -> BTreeSet<usize> {
        let mut seen: BTreeSet<usize> = BTreeSet::new();
        let mut open: Vec<usize> = from.to_vec();
        while let Some(at) = open.pop() {
            if closed.contains(&at) || !seen.insert(at) {
                continue;
            }
            open.extend(self.links.iter().filter(|l| l.from == at).map(|l| l.to));
        }
        seen
    }

    /// The names of the nodes that can run before one.
    pub(super) fn before(&self, node: usize) -> Vec<String> {
        let leads =
            |from: &usize| *from != node && self.reach(&[*from], &BTreeSet::new()).contains(&node);
        let all = (0..self.nodes.len()).filter(leads);
        all.map(|at| self.nodes[at].name.clone()).collect()
    }

    /// The nodes a model, a memory or a tool hangs from.
    pub(super) fn owners(&self, part: usize) -> Vec<usize> {
        let of = self.parts.iter().filter(|p| p.node == part);
        of.map(|p| p.of).collect()
    }

    /// The model that hangs from a node, whose credential the call uses.
    pub(super) fn model_of(&self, node: &Node) -> Option<&Node> {
        let at = self.find(&node.name)?;
        let role = |p: &&Part| p.of == at && p.role == "ai_languageModel";
        let part = self.parts.iter().find(role)?;
        self.nodes.get(part.node)
    }

    /// Whether some expression names this node.
    pub(super) fn is_read(&self, name: &str) -> bool {
        let quoted = Value::String(name.to_owned()).to_string();
        let name = quoted.trim_matches('"');
        let read = |n: &Node| {
            let text = n.params.to_string();
            text.contains(&format!("$('{name}')"))
                || text.contains(&format!("$(\\\"{name}\\\")"))
                || text.contains(&format!("$node[\\\"{name}\\\"]"))
        };
        self.nodes.iter().any(read)
    }

    /// Every part under a node, the parts of its parts included.
    pub(super) fn under(&self, node: usize) -> BTreeSet<usize> {
        let mut all = BTreeSet::new();
        let mut open = vec![node];
        while let Some(at) = open.pop() {
            let of = self.parts.iter().filter(|p| p.of == at).map(|p| p.node);
            let new: Vec<usize> = of.filter(|p| !all.contains(p)).collect();
            all.extend(&new);
            open.extend(new);
        }
        all
    }

    /// The parts of a node by their role.
    pub(super) fn parts_of(&self, node: usize) -> BTreeMap<&str, Vec<usize>> {
        let mut out: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
        for part in self.parts.iter().filter(|p| p.of == node) {
            if !self.nodes[part.node].disabled {
                out.entry(&part.role).or_default().push(part.node);
            }
        }
        out
    }
}
