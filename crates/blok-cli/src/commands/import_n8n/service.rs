//! The nodes that call a service: each becomes a ready Node of the catalog, between a step that
//! makes its input and one that gives back the items n8n would have given. `services.json` says
//! which Node answers for which operation, and how the fields turn into each other.
use std::sync::OnceLock;

use serde::Deserialize;
use serde_json::{Map, Value};

use super::export::Node;
use super::js::{Js, key, wrap};
use super::made::{Arg, Call, Code, ITEMS, Link, Made, SERVICES, Shape, with_params};

#[derive(Debug, Deserialize)]
pub(super) struct Entry {
    #[serde(rename = "type")]
    pub kind: String,
    /// The parameters that pick this entry: one of the values, null when the field is absent.
    #[serde(default)]
    pub when: Map<String, Value>,
    /// A word of the package the node comes in, when two packages name a node alike.
    #[serde(default)]
    pub package: Option<String>,
    /// The versions of the node it is for: from `since` on, and before `until`.
    #[serde(default)]
    pub since: Option<f64>,
    #[serde(default)]
    pub until: Option<f64>,
    /// Parameters that must be filled in, and ones that must not.
    #[serde(default)]
    pub only: Vec<String>,
    #[serde(default)]
    pub without: Vec<String>,
    pub node: String,
    /// The Node's handles, each with a connection of its own name; `handle=name` gives another.
    #[serde(default)]
    pub connections: Vec<String>,
    /// The parameters it carries over; the others go in the report.
    #[serde(default)]
    pub params: Vec<String>,
    /// The Node's input fields.
    pub fields: Vec<String>,
    pub inputs: String,
    #[serde(default)]
    pub keep: Option<String>,
    pub items: String,
    #[serde(default)]
    pub note: Option<String>,
    /// More calls after the first one, each made from the answer before it.
    #[serde(default)]
    pub then: Vec<Next>,
    /// One call for all the items that arrived.
    #[serde(default)]
    pub once: bool,
}

/// One more call: `inputs` and `keep` are JavaScript about the answer before it (`out`) and what
/// was kept (`input`).
#[derive(Debug, Deserialize)]
pub(super) struct Next {
    pub name: String,
    pub node: String,
    #[serde(default)]
    pub connections: Vec<String>,
    pub fields: Vec<String>,
    pub inputs: String,
    #[serde(default)]
    pub keep: Option<String>,
}

/// The table of services, read once.
pub(super) fn entries() -> &'static [Entry] {
    static ENTRIES: OnceLock<Vec<Entry>> = OnceLock::new();
    ENTRIES.get_or_init(|| serde_json::from_str(include_str!("services.json")).unwrap_or_default())
}

/// Parameters that only say which operation it is.
const PICKERS: &[&str] = &["resource", "operation", "authentication"];

pub(super) fn translate(node: &Node) -> Option<Result<Made, String>> {
    let mut of_kind = entries().iter().filter(|e| names(e, node)).peekable();
    of_kind.peek()?;
    let pattern = |c: char| matches!(c, '*' | '?' | '{' | '[');
    let path = node.word("fileSelector");
    if node.kind == "readWriteFile" && !path.starts_with('=') && path.contains(pattern) {
        return Some(Err(
            "it reads every file that fits a pattern: list them with s3/list-objects@1 and read each one with s3/get-object@1".to_owned(),
        ));
    }
    let found = of_kind.find(|e| fits(e, node));
    Some(found.map(|e| made(e, node)).ok_or_else(|| {
        let of = [node.word("resource"), node.word("operation")];
        let words: Vec<&str> = of.into_iter().filter(|w| !w.is_empty()).collect();
        format!("the operation \"{}\" of {}", words.join(" "), node.kind)
    }))
}

fn names(entry: &Entry, node: &Node) -> bool {
    let package = entry.package.as_ref();
    entry.kind == node.kind && package.is_none_or(|word| node.package.contains(word))
}

fn fits(entry: &Entry, node: &Node) -> bool {
    let of_age = entry.since.is_none_or(|v| node.version >= v)
        && entry.until.is_none_or(|v| node.version < v);
    let empty = |path: &String| is_nothing(node.param(path));
    if !of_age || entry.only.iter().any(empty) || !entry.without.iter().all(empty) {
        return false;
    }
    entry.when.iter().all(|(path, values)| {
        let given = node.param(path);
        values.as_array().is_some_and(|all| all.contains(given))
    })
}

fn made(entry: &'static Entry, node: &Node) -> Made {
    let mut js = Js::default();
    let mut review = Vec::new();
    let params = Params {
        carried: &entry.params,
        js: &mut js,
        left: Vec::new(),
        notes: &mut review,
    }
    .read(node);
    let (params, left) = params;
    let keep = entry.keep.as_deref();
    let given = given(&entry.inputs, keep);
    js.ours(&given, &helpers());
    let mut prepare = Code::new(
        "prepare",
        vec![Arg::Block(with_params(&params, &given))],
        js,
    );
    prepare.option("zone", "undefined");
    if !entry.inputs.contains("options.zone") {
        prepare.options.clear();
    }
    if entry.once {
        prepare.option("first", "true");
        prepare.js.scope.insert("arrived".to_owned());
    }
    let mut after = Js::default();
    after.ours(&entry.items, &helpers());
    let body = entry.items.clone();
    let results = results(body, after);
    if !left.is_empty() {
        review.push(format!("not carried over: {}", left.join(", ")));
    }
    review.extend(entry.note.clone());
    let first = call(&entry.node, &entry.fields, &entry.connections, node);
    if entry.then.is_empty() {
        return Made {
            became: entry.node.clone(),
            review,
            ..service(prepare, first, results)
        };
    }
    Made {
        became: format!("{}, {} calls", entry.node, entry.then.len() + 1),
        review,
        ..several(prepare, first, &entry.then, results, node)
    }
}

pub(super) fn helpers() -> Vec<&'static str> {
    ITEMS.iter().chain(SERVICES).copied().collect()
}

/// `{ call, keep }`, what `prepare` wants for each item.
pub(super) fn given(call: &str, keep: Option<&str>) -> String {
    let mut parts = vec![format!("call: {call}")];
    if let Some(keep) = keep {
        parts.push(format!("keep: {keep}"));
    }
    wrap("{ ", &parts, " }")
}

/// The step after the call: `(out, input) => items`.
pub(super) fn results(items: String, js: Js) -> Code {
    let body = if items.starts_with('{') {
        format!("({items})")
    } else {
        items
    };
    let names = if ["input.", "input,", "input)"]
        .iter()
        .any(|i| body.contains(i))
    {
        "(out, input)"
    } else {
        "(out)"
    };
    Code::new(
        "results",
        vec![Arg::Plain(format!("{names} => {body}"))],
        js,
    )
}

/// A service that takes several calls, one after the other.
fn several(prepare: Code, first: Call, more: &'static [Next], results: Code, node: &Node) -> Made {
    let Shape::Service {
        prepare,
        call: mut now,
        results,
    } = service(prepare, first, results).shape
    else {
        return Made::default();
    };
    let mut links = Vec::new();
    let mut name = "first";
    for next in more {
        let given = given(&next.inputs, next.keep.as_deref());
        let mut js = Js::default();
        js.ours(&given, &helpers());
        let mut then = Code::new(
            "onward",
            vec![Arg::Plain(format!("(out, input) => ({given})"))],
            js,
        );
        then.input = Some(vec![("results", "array"), ("sent", "object")]);
        then.outputs.clone_from(&prepare.outputs);
        links.push(Link {
            name,
            call: now,
            part: None,
            then,
        });
        now = call(&next.node, &next.fields, &next.connections, node);
        name = &next.name;
    }
    links.push(Link {
        name,
        call: now,
        part: None,
        then: *results,
    });
    Made {
        outputs: vec!["items".to_owned()],
        shape: Shape::Chain { prepare, links },
        ..Made::default()
    }
}

/// The three steps of a service.
pub(super) fn service(mut prepare: Code, call: Call, mut results: Code) -> Made {
    prepare.outputs = ["items", "kept", "parents", "failed"]
        .map(str::to_owned)
        .to_vec();
    results.input = Some(vec![
        ("results", "array"),
        ("sent", "object"),
        ("errors", "array"),
    ]);
    results.outputs = vec!["items".to_owned()];
    Made {
        outputs: vec!["items".to_owned()],
        shape: Shape::Service {
            prepare: Box::new(prepare),
            call,
            results: Box::new(results),
        },
        ..Made::default()
    }
}

fn call(ready: &str, fields: &[String], connections: &[String], node: &Node) -> Call {
    let handles = connections.iter().map(|one| {
        let (handle, name) = one.split_once('=').unwrap_or((one, one));
        (handle.to_owned(), name.to_owned())
    });
    Call {
        node: ready.to_owned(),
        fields: fields.to_vec(),
        connect: handles.collect(),
        retries: node.retries,
        catches: false,
        ..Call::default()
    }
}

/// Reads the parameters of a node as one JavaScript object.
struct Params<'a> {
    carried: &'a [String],
    js: &'a mut Js,
    left: Vec<String>,
    notes: &'a mut Vec<String>,
}

impl Params<'_> {
    fn read(mut self, node: &Node) -> (String, Vec<String>) {
        let empty = Map::new();
        let all = node.params.as_object().unwrap_or(&empty);
        let parts = self.object(all, "");
        (wrap("{ ", &parts, " }"), self.left)
    }

    fn object(&mut self, all: &Map<String, Value>, under: &str) -> Vec<String> {
        let mut parts = Vec::new();
        for (name, value) in all {
            let path = if under.is_empty() {
                name.clone()
            } else {
                format!("{under}.{name}")
            };
            if is_nothing(value) {
                continue;
            }
            let inside = format!("{path}.");
            if self.carried.contains(&path) {
                let made = self.field(name, value);
                parts.push(format!("{}: {made}", key(name)));
            } else if let (true, Some(inner)) = (
                self.carried.iter().any(|p| p.starts_with(&inside)),
                value.as_object(),
            ) {
                let made = self.object(inner, &path);
                if !made.is_empty() {
                    parts.push(format!("{}: {}", key(name), wrap("{ ", &made, " }")));
                }
            } else if !PICKERS.contains(&path.as_str()) {
                self.left.push(path);
            }
        }
        parts
    }

    fn field(&mut self, name: &str, value: &Value) -> String {
        if value["mappingMode"].is_string() {
            return self.js.value(&columns(value));
        }
        if value["__rl"] == Value::Bool(true) {
            let mut notes = Vec::new();
            let made = picked(name, value, self.js, &mut notes);
            self.notes.append(&mut notes);
            return made;
        }
        self.js.value(value)
    }
}

fn is_nothing(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
        _ => false,
    }
}

/// A thing picked from a list, by its id or by its address.
pub(super) fn picked(name: &str, value: &Value, js: &mut Js, notes: &mut Vec<String>) -> String {
    let given = &value["value"];
    let mode = value["mode"].as_str().unwrap_or("id");
    if name == "sheetName" && mode != "name" {
        let id = given.as_str().is_none_or(|v| {
            v.starts_with("gid=") || v.chars().all(|c| c.is_ascii_digit()) || mode == "url"
        });
        return match value["cachedResultName"].as_str() {
            Some(tab) => js.value(&Value::String(tab.to_owned())),
            None if id => {
                notes.push(
                    "the sheet's tab came as a number: write its name where the step says sheetName"
                        .to_owned(),
                );
                js.value(given)
            }
            None => js.value(given),
        };
    }
    // Jira's node keeps a number for these, and its API here takes the name.
    let named = matches!(name, "issueType" | "statusId");
    if let (true, Some(label)) = (named, value["cachedResultName"].as_str()) {
        return js.value(&Value::String(label.to_owned()));
    }
    let code = js.value(given);
    if mode == "url" {
        js.helpers.insert("idFromUrl".to_owned());
        return format!("idFromUrl({code})");
    }
    code
}

/// The columns of a sheet or table, in the order they had there.
fn columns(value: &Value) -> Value {
    let order: Vec<Value> = value["schema"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|c| c["removed"] != Value::Bool(true) && c["id"] != "row_number")
        .map(|c| c["id"].clone())
        .collect();
    let mut out = Map::new();
    out.insert("mappingMode".to_owned(), value["mappingMode"].clone());
    for name in ["value", "matchingColumns"] {
        if !is_nothing(&value[name]) {
            out.insert(name.to_owned(), value[name].clone());
        }
    }
    if !order.is_empty() {
        out.insert("order".to_owned(), Value::Array(order));
    }
    Value::Object(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use blok_lower::script;

    #[test]
    fn every_entry_of_the_table_reads_as_javascript() {
        assert!(entries().len() > 80);
        for e in entries() {
            let next = e
                .then
                .iter()
                .flat_map(|n| [Some(&n.inputs), n.keep.as_ref()]);
            let own = [Some(&e.inputs), e.keep.as_ref(), Some(&e.items)];
            for code in own.into_iter().chain(next).flatten() {
                let read = script::expression(code);
                assert!(read.is_ok(), "{} {code}: {read:?}", e.node);
            }
        }
    }
}
