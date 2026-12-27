//! What a node becomes: the handlers written for it, the ready Node it calls, and what the
//! report says of it.
use std::collections::BTreeSet;
use std::fmt::Write as _;

use serde_json::{Value, json};

use super::js::{Js, indent, key};

/// The names files/items.mjs gives to a handler.
pub(super) const ITEMS: &[&str] = &[
    "list",
    "get",
    "file",
    "fileText",
    "upload",
    "downloaded",
    "binary",
    "put",
    "idFromUrl",
    "isEmpty",
    "typed",
    "text",
    "written",
    "json",
    "read",
    "ext",
    "form",
    "digest",
    "signed",
    "pageTurns",
    "called",
    "whole",
    "nested",
    "moment",
    "withoutKeys",
    "sqlRows",
    "sqlValues",
    "filled",
    "plainText",
    "sentFile",
    "calculate",
    "sheet",
    "sheetItems",
];
/// The ones of files/texts.mjs.
const TEXTS: &[&str] = &[
    "markdownOf",
    "htmlTable",
    "fromXml",
    "toXml",
    "oldDate",
    "newDate",
];
/// And the ones files/services.mjs gives.
pub(super) const SERVICES: &[&str] = &[
    "row",
    "cells",
    "fields",
    "filters",
    "properties",
    "page",
    "when",
    "mail",
    "attachments",
    "conversation",
    "shape",
    "inside",
    "answered",
    "question",
    "replied",
    "without",
    "asking",
    "spoken",
    "place",
    "stored",
    "bytes",
    "present",
    "instant",
    "sound",
    "soundName",
    "pictures",
    "graph",
    "perplexed",
    "templated",
    "blocks",
    "naming",
    "needed",
    "sorting",
    "sorted",
    "sortedInto",
    "feeling",
    "felt",
    "telling",
    "allTexts",
    "textOf",
    "segment",
    "writer",
    "littleText",
    "posted",
    "appointment",
    "formSaid",
    "happened",
    "submitted",
    "image",
    "images",
    "itemsOf",
    "asList",
    "answering",
    "drawn",
    "address",
    "report",
    "reported",
    "task",
    "person",
    "people",
    "slides",
    "free",
    "mailed",
    "mailsFrom",
    "outlook",
    "shortMail",
    "outgoing",
    "sheetRows",
    "shopId",
    "sought",
    "company",
    "activity",
    "issue",
    "inline",
    "plainIds",
    "chosen",
    "byId",
    "quoted",
    "ran",
    "resized",
    "record",
    "soql",
    "customs",
    "contacts",
    "deal",
    "integer",
    "pairs",
    "sender",
    "dataUrl",
    "spokenIn",
    "beneath",
];

/// The functions of files/vectors.mjs.
const VECTORS: &[&str] = &[
    "documents",
    "chunks",
    "rows",
    "stored",
    "questions",
    "searches",
    "found",
    "ranking",
    "contexts",
    "replies",
    "remember",
    "recall",
];

/// The functions of files/lists.mjs.
const LISTS: &[&str] = &["unseen", "forgotten", "compared", "renaming", "unpacked"];

/// The functions of files/pages.mjs.
const PAGES: &[&str] = &["asked", "heard", "closing"];

/// An argument of the shared function that makes a handler.
#[derive(Debug, Clone)]
pub(super) enum Arg {
    Plain(String),
    /// The body of `(scope) => ..`.
    Scoped(String),
    /// The statements of `async (scope) => { .. }`.
    Block(String),
}

/// One generated handler.
#[derive(Debug, Clone, Default)]
pub(super) struct Code {
    /// The shared function that makes it: `set`, `branch`, `prepare`, ...
    pub make: &'static str,
    pub args: Vec<Arg>,
    pub js: Js,
    pub outputs: Vec<String>,
    /// More outputs, which hold something else than items: name and JSON Schema type.
    pub others: Vec<(&'static str, &'static str)>,
    /// Its `options`, as JavaScript.
    pub options: Vec<(&'static str, String)>,
    /// Its input has one list for each input of the node (Merge).
    pub many_inputs: bool,
    /// Its input is not a list of items: name and type of each field.
    pub input: Option<Vec<(&'static str, &'static str)>>,
    pub errors: Vec<&'static str>,
    pub about: String,
    /// It reads or writes the project's database: the effect of its contract.
    pub database: Option<&'static str>,
    /// Its options as a whole, in place of `options`.
    pub whole_options: Option<String>,
    /// The person's Python it runs, in a Python handler.
    pub python: Option<super::python::Python>,
}

/// A step that calls a ready Node, or another workflow, once for each item.
#[derive(Debug, Clone, Default)]
pub(super) struct Call {
    pub node: String,
    pub fields: Vec<String>,
    /// The Node's handle and the connection's name in the app.
    pub connect: Vec<(String, String)>,
    pub retries: Option<u64>,
    /// An error of the call reaches the step after it, instead of ending the run.
    pub catches: bool,
    /// It follows the pages of the answer: the handler that says how.
    pub pages: Option<Box<Code>>,
    /// Inputs that are the same for every item.
    pub same: serde_json::Map<String, Value>,
}

/// One call of a chain: every item of the step before it, and the handler that reads the answers.
#[derive(Debug, Clone)]
pub(super) struct Link {
    /// What its step is called, after the node's own name.
    pub name: &'static str,
    pub call: Call,
    /// The part whose credential the call uses.
    pub part: Option<usize>,
    pub then: Code,
}

#[derive(Debug, Clone, Default)]
pub(super) enum Shape {
    /// Nothing to do: what arrives goes on.
    #[default]
    Skip,
    Step(Box<Code>),
    Service {
        prepare: Box<Code>,
        call: Call,
        results: Box<Code>,
    },
    /// Several calls, one after the other: each handler makes the items of the next call.
    Chain {
        prepare: Box<Code>,
        links: Vec<Link>,
    },
    /// Loop Over Items.
    Loop {
        size: String,
    },
    /// A wait the workflow makes itself, until the time the step gives.
    Wait(Box<Code>),
    /// A question to somebody outside: a step that asks, a wait, and one that reads the answer.
    Page {
        ask: Box<Code>,
        hear: Box<Code>,
    },
}

#[derive(Debug, Clone, Default)]
pub(super) struct Made {
    pub shape: Shape,
    pub outputs: Vec<String>,
    /// What is still missing: the run stops there.
    pub missing: Vec<String>,
    /// What a person has to look at.
    pub review: Vec<String>,
    /// The named query its call runs.
    pub query: Option<String>,
    /// How it asks a person: the channel of workflows/approvals/ask@1.
    pub asks_on: Option<&'static str>,
    /// The provider of the agent it is.
    pub agent: Option<super::agents::Provider>,
    /// The tool of an agent it is.
    pub tool: Option<super::tools::Tool>,
    /// The parts that hang from it, at any depth, whose work it does.
    pub parts: BTreeSet<usize>,
    /// It keeps vectors in the project's database.
    pub remembers: bool,
    /// The data table it works on.
    pub table: Option<super::tables::Table>,
    /// How the report names what it became.
    pub became: String,
}

impl Made {
    pub(super) fn missing(why: impl Into<String>) -> Self {
        Self {
            missing: vec![why.into()],
            ..Self::default()
        }
    }

    /// The steps its expressions read.
    pub(super) fn reads(&self) -> BTreeSet<String> {
        let codes = self.codes();
        codes.iter().flat_map(|c| c.js.steps.clone()).collect()
    }

    pub(super) fn codes(&self) -> Vec<&Code> {
        match &self.shape {
            Shape::Step(code) | Shape::Wait(code) => vec![code],
            Shape::Page { ask, hear } => vec![ask, hear],
            Shape::Service {
                prepare,
                call,
                results,
            } => {
                let pages = call.pages.as_deref();
                [&**prepare, results].into_iter().chain(pages).collect()
            }
            Shape::Chain { prepare, links } => {
                let first: &Code = prepare;
                std::iter::once(first)
                    .chain(links.iter().map(|link| &link.then))
                    .collect()
            }
            Shape::Skip | Shape::Loop { .. } => Vec::new(),
        }
    }

    /// The calls it makes, each with the part whose credential it uses.
    pub(super) fn calls(&self) -> Vec<(&Call, Option<usize>)> {
        match &self.shape {
            Shape::Service { call, .. } => vec![(call, None)],
            Shape::Chain { links, .. } => links.iter().map(|l| (&l.call, l.part)).collect(),
            _ => Vec::new(),
        }
    }

    pub(super) fn calls_mut(&mut self) -> Vec<(&mut Call, Option<usize>)> {
        match &mut self.shape {
            Shape::Service { call, .. } => vec![(call, None)],
            Shape::Chain { links, .. } => links.iter_mut().map(|l| (&mut l.call, l.part)).collect(),
            _ => Vec::new(),
        }
    }

    pub(super) fn codes_mut(&mut self) -> Vec<&mut Code> {
        match &mut self.shape {
            Shape::Step(code) | Shape::Wait(code) => vec![code],
            Shape::Page { ask, hear } => vec![ask, hear],
            Shape::Service {
                prepare,
                call,
                results,
            } => {
                let pages = call.pages.as_deref_mut();
                [&mut **prepare, results].into_iter().chain(pages).collect()
            }
            Shape::Chain { prepare, links } => {
                let first: &mut Code = prepare;
                std::iter::once(first)
                    .chain(links.iter_mut().map(|link| &mut link.then))
                    .collect()
            }
            Shape::Skip | Shape::Loop { .. } => Vec::new(),
        }
    }
}

impl Code {
    pub(super) fn new(make: &'static str, args: Vec<Arg>, js: Js) -> Self {
        Self {
            make,
            args,
            js,
            ..Self::default()
        }
    }

    pub(super) fn uses_services(&self) -> bool {
        let of = |h: &String| SERVICES.contains(&h.as_str());
        self.js.helpers.iter().any(of)
    }

    pub(super) fn uses_texts(&self) -> bool {
        let of = |h: &String| TEXTS.contains(&h.as_str());
        self.js.helpers.iter().any(of)
    }

    pub(super) fn uses_lists(&self) -> bool {
        LISTS.contains(&self.make)
    }

    /// The shared file its function comes from, besides files/items.mjs.
    fn home(&self) -> Option<&'static str> {
        if self.uses_vectors() {
            Some("vectors")
        } else if self.uses_lists() {
            Some("lists")
        } else if self.uses_pages() {
            Some("pages")
        } else {
            self.database.map(|_| "tables")
        }
    }

    pub(super) fn uses_vectors(&self) -> bool {
        VECTORS.contains(&self.make)
    }

    pub(super) fn uses_pages(&self) -> bool {
        PAGES.contains(&self.make)
    }

    /// Whether it reads the run's own address: the page it asks on, or a call that goes on with it.
    pub(super) fn wants_address(&self) -> bool {
        self.js.env.contains(super::js::APP_URL) || matches!(self.make, "asked" | "closing")
    }

    /// Whether another handler of the same node comes after it.
    pub(super) fn goes_on(&self) -> bool {
        matches!(self.make, "prepare" | "onward" | "asked" | "paged")
            || self.others.iter().any(|(name, _)| *name == "held")
    }

    pub(super) fn option(&mut self, name: &'static str, value: impl Into<String>) {
        self.options.push((name, value.into()));
    }

    /// The handler's file, for a step in `nodes/v1/<workflow>/<step>/`.
    pub(super) fn handler(&self) -> String {
        if let Some(python) = &self.python {
            return python.handler(&self.about, &self.options);
        }
        let mut out = String::new();
        for line in self.about.lines() {
            let _ = writeln!(out, "// {line}");
        }
        out.push_str(&self.imports());
        let names: BTreeSet<&str> = self.js.scope.iter().map(String::as_str).collect();
        let scope = if names.is_empty() {
            "()".to_owned()
        } else {
            let names: Vec<&str> = names.into_iter().collect();
            format!("({{ {} }})", names.join(", "))
        };
        let options: Vec<String> = self
            .options
            .iter()
            .map(|(k, v)| format!("{}: {v}", key(k)))
            .collect();
        let options = match &self.whole_options {
            Some(whole) => whole.clone(),
            None => super::js::wrap("{ ", &options, " }"),
        };
        let _ = writeln!(out, "\nconst options = {options};\n");
        let mut args = vec!["options".to_owned()];
        args.extend(self.args.iter().map(|arg| match arg {
            Arg::Plain(code) => code.clone(),
            Arg::Scoped(body) if body.starts_with('{') => format!("{scope} => ({body})"),
            Arg::Scoped(body) => format!("{scope} => {body}"),
            Arg::Block(body) => format!("async {scope} => {{\n{body}\n}}"),
        }));
        let _ = writeln!(out, "export default {}({});", self.make, args.join(", "));
        out
    }

    fn imports(&self) -> String {
        let mut out = String::new();
        let picked = |all: &[&str]| -> Vec<String> {
            let of = |h: &&String| all.contains(&h.as_str());
            self.js.helpers.iter().filter(of).cloned().collect()
        };
        if self.js.searches() {
            out.push_str("import \"../../n8n/jmespath/jmespath.mjs\";\n");
        }
        if self.js.helpers.contains("require") {
            out.push_str("import { createRequire } from \"node:module\";\n");
        }
        let mut names = picked(ITEMS);
        if self.home().is_none() {
            names.push(self.make.to_owned());
        }
        names.sort_unstable();
        names.dedup();
        if !names.is_empty() {
            let _ = writeln!(
                out,
                "import {{ {} }} from \"../../n8n/lib/items.mjs\";",
                names.join(", ")
            );
        }
        if let Some(home) = self.home() {
            let _ = writeln!(
                out,
                "import {{ {} }} from \"../../n8n/{home}/{home}.mjs\";",
                self.make
            );
        }
        let services = picked(SERVICES);
        if !services.is_empty() {
            let _ = writeln!(
                out,
                "import {{ {} }} from \"../../n8n/services/services.mjs\";",
                services.join(", ")
            );
        }
        let texts = picked(TEXTS);
        if !texts.is_empty() {
            let _ = writeln!(
                out,
                "import {{ {} }} from \"../../n8n/texts/texts.mjs\";",
                texts.join(", ")
            );
        }
        if self.js.uses_dates {
            let names: Vec<&str> = self.js.dates.iter().map(String::as_str).collect();
            let from = if names.is_empty() {
                String::new()
            } else {
                format!("{{ {} }} from ", names.join(", "))
            };
            let _ = writeln!(out, "import {from}\"../../n8n/dates/dates.mjs\";");
        }
        if self.js.helpers.contains("require") {
            out.push_str("\nconst require = createRequire(import.meta.url);\n");
        }
        out
    }

    /// The handler's contract.
    pub(super) fn contract(&self, id: &str) -> Value {
        let mut modules = vec!["n8n/lib@1"];
        if self.uses_services() {
            modules.push("n8n/services@1");
        }
        if self.uses_texts() {
            modules.push("n8n/texts@1");
        }
        if self.js.uses_dates {
            modules.push("n8n/dates@1");
        }
        if self.js.searches() {
            modules.push("n8n/jmespath@1");
        }
        match self.home() {
            Some("vectors") => modules.push("n8n/vectors@1"),
            Some("lists") => modules.push("n8n/lists@1"),
            Some("pages") => modules.push("n8n/pages@1"),
            Some(_) => modules.push("n8n/tables@1"),
            None => {}
        }
        let mut effects: Vec<&str> = self.database.into_iter().collect();
        if self.js.keeps_state {
            effects.push("kv");
        }
        if self.js.calls_out {
            effects.push("network");
        }
        let mut uses = json!({ "modules": modules });
        if let Some(python) = &self.python {
            uses = json!({ "modules": ["n8n/python@1"] });
            let packages = python.contract_packages();
            if !packages.is_empty() {
                uses["packages"] = packages.into();
            }
        }
        let contract = json!({
            "id": id,
            "description": self.about.lines().next().unwrap_or("A step brought from n8n."),
            "input": self.input_schema(),
            "output": self.output_schema(),
            "errors": self.errors(),
            "effects": effects,
            "uses": uses,
            "reuse": {
                "checked": self.checked(),
                "why": self.why()
            }
        });
        contract
    }

    fn checked(&self) -> &'static [&'static str] {
        match self.database {
            _ if self.uses_lists() => &["once/claim@1", "data/diff@1", "data/map@1"],
            Some(_) => &["db/query@1", "db/write@1"],
            None => &["data/map@1", "data/filter@1", "http/request@1"],
        }
    }

    fn why(&self) -> &'static str {
        match self.database {
            _ if self.uses_vectors() => {
                "It keeps what this step of the n8n workflow did with its texts and their vectors, between the ready Nodes that make and keep them."
            }
            _ if self.uses_pages() => {
                "It keeps what this step of the n8n workflow asked somebody, for the route that shows it."
            }
            Some(_) if !self.uses_lists() => {
                "It keeps what this step of the n8n workflow did with a data table: which columns and conditions there are comes with each item."
            }
            _ => "It keeps what this step of the n8n workflow did with its list of items.",
        }
    }

    pub(super) fn errors(&self) -> Vec<&'static str> {
        let mut errors = self.errors.clone();
        if !matches!(
            self.make,
            "results"
                | "onward"
                | "stored"
                | "replies"
                | "start"
                | "answer"
                | "collected"
                | "heard"
                | "closing"
                | "turns"
                | "taken"
                | "turn"
                | "ended"
        ) {
            errors.push("expression_failed");
        }
        if self.options.iter().any(|(k, _)| *k == "pending") {
            errors.push("not_translated");
        }
        // An answer that says something else than what the step reads stops the run by name.
        if matches!(self.make, "results" | "onward" | "paged")
            || self.options.iter().any(|(k, _)| *k == "never")
        {
            errors.push("call_failed");
        }
        errors.sort_unstable();
        errors.dedup();
        errors
    }

    fn input_schema(&self) -> Value {
        if let Some(fields) = &self.input {
            let of = |(name, kind): &(&str, &str)| ((*name).to_owned(), typed(kind));
            let all: serde_json::Map<String, Value> = fields.iter().map(of).collect();
            return json!({ "type": "object", "properties": all });
        }
        let list = if self.many_inputs { "inputs" } else { "items" };
        let mut all = json!({ list: { "type": "array" } });
        if !self.js.steps.is_empty() {
            all["nodes"] = json!({ "type": "object" });
        }
        if !self.js.env.is_empty() {
            all["env"] = json!({ "type": "object" });
        }
        if self.js.scope.contains("$fromAI") || self.make == "tool" {
            all["ai"] = json!({ "type": "object" });
        }
        if self.js.scope.contains("$runIndex") {
            all["run"] = json!({ "type": "integer" });
        }
        if self.wants_address() {
            all["address"] = json!({ "type": "string" });
        }
        json!({ "type": "object", "properties": all, "required": [list] })
    }

    fn output_schema(&self) -> Value {
        let mut all = serde_json::Map::new();
        for name in &self.outputs {
            all.insert(name.clone(), json!({ "type": "array" }));
        }
        for (name, kind) in &self.others {
            all.insert((*name).to_owned(), typed(kind));
        }
        // Before a page it gives the request, after it the answer.
        let every = self.make != "paged";
        let names: Vec<&String> = all.keys().filter(|_| every).collect();
        json!({
            "type": "object", "properties": all, "required": names,
            "additionalProperties": false
        })
    }
}

/// A schema of one type; `any` takes everything.
fn typed(kind: &str) -> Value {
    if kind == "any" {
        json!({})
    } else {
        json!({ "type": kind })
    }
}

/// `const p = {..}; return {..}` as a handler's body.
pub(super) fn with_params(params: &str, given: &str) -> String {
    after(&format!("const p = {params};"), given)
}

/// What `prepare` gives for an item, after some statements.
pub(super) fn after(first: &str, given: &str) -> String {
    let body = format!("{first}\nreturn {given};");
    format!("  {}", indent(&body))
}
