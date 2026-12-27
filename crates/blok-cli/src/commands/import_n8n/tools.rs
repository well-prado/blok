//! What hangs from an agent as a tool becomes a workflow of its own, which the agent of
//! `@blok/agent` runs when the model asks: the same steps the node would be in the flow, with what
//! the model fills (`$fromAI`) as the workflow's `input`. An MCP server's become two workflows,
//! one that lists its tools and one that runs one.
use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use super::called::Index;
use super::export::{Node, Workflow, slug};
use super::flow::{Flow, Space};
use super::js::{Js, key, literal, wrap};
use super::made::{Arg, Code, Made, Shape};
use super::triggers::server_name;

/// A value the model fills.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Asked {
    pub name: String,
    pub about: String,
    pub kind: String,
    /// What it is worth when the model leaves it out.
    pub otherwise: Option<Value>,
}

/// An MCP server: the only tools of it that are offered, all when empty.
#[derive(Debug, Clone, Default)]
pub(super) struct Server {
    pub only: Vec<String>,
    /// The name of its connection.
    pub connection: String,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Tool {
    /// The name the model reads.
    pub name: String,
    pub about: String,
    /// The schema of what the model fills.
    pub input: Value,
    pub server: Option<Server>,
}

/// The names of a step's scope that come from the agent's own item.
const OF_ITEM: &[&str] = &[
    "$json",
    "$binary",
    "$data",
    "$input",
    "$",
    "$node",
    "$items",
    "$item",
    "items",
    "item",
    "arrived",
    "handed",
    "$prevNode",
];
const THINK: &str = "Use the tool to think about something. It will not obtain new information or change the database, but just append the thought to the log. Use it when complex reasoning or some cache memory is needed.";
const CALCULATE: &str = "Useful for getting the result of a math expression. The input to this tool should be a valid mathematical expression that could be executed by a simple calculator.";
const WIKIPEDIA: &str =
    "Finds articles of Wikipedia about a subject and answers the beginning of each one.";

impl Workflow {
    /// The MCP server a tool hangs from.
    pub(super) fn served_by(&self, at: usize) -> Option<&Node> {
        let owners = self.parts.iter().filter(|p| p.node == at);
        let mut owners = owners.map(|p| &self.nodes[p.of]);
        owners.find(|node| node.kind == "mcpTrigger")
    }

    pub(super) fn is_tool(&self, at: usize) -> bool {
        self.parts
            .iter()
            .any(|p| p.node == at && p.role == "ai_tool")
    }
}

pub(super) fn translate(wf: &Workflow, at: usize, index: &Index) -> Made {
    let node = &wf.nodes[at];
    let mut tool = Tool {
        name: name(node),
        about: about(node),
        ..Tool::default()
    };
    if node.kind == "mcpClientTool" && node.package.contains("langchain") {
        let read = match wf.served_by(at) {
            Some(_) => Err("it offers the tools of another MCP server: give that server's address to the clients".to_owned()),
            None => server(node),
        };
        return match read {
            Ok(server) => {
                let mut review = Vec::new();
                if server.only.is_empty() {
                    review.push("a tool the server adds later is offered too: `only` in the agent's step, with their names, keeps the ones you want".to_owned());
                }
                if on_events(node) {
                    review.push("its server spoke the old SSE transport: the `url` of its connection has to be the server's Streamable HTTP address".to_owned());
                }
                // Without its query, which may hold a key.
                let at = address(node).split('?').next().unwrap_or("");
                if !at.is_empty() && !at.starts_with('=') {
                    review.push(format!("the `url` of its connection was {at}"));
                }
                tool.server = Some(server);
                Made {
                    became: "mcp/list-tools@1 and mcp/call-tool@1".to_owned(),
                    review,
                    tool: Some(tool),
                    ..Made::default()
                }
            }
            Err(why) => Made {
                tool: Some(tool),
                ..Made::missing(why)
            },
        };
    }
    let (made, input) = match work(wf, at, index) {
        Ok(done) => done,
        Err(why) => (Made::missing(why), None),
    };
    tool.input = input.unwrap_or_else(|| schema(&asked(&node.params)));
    let mut made = made;
    for (call, _) in made.calls_mut() {
        // The model reads an error at once, and says itself whether to try again.
        call.retries = call.retries.or(Some(0));
    }
    Made {
        tool: Some(tool),
        ..made
    }
}

/// What the tool does, and the schema of its input when `$fromAI` does not say it.
fn work(wf: &Workflow, at: usize, index: &Index) -> Result<(Made, Option<Value>), String> {
    let node = &wf.nodes[at];
    let text = json!({ "type": "object", "properties": { "input": { "type": "string" } },
        "required": ["input"], "additionalProperties": false });
    match node.kind.as_str() {
        "toolThink" => Ok((own("return query;", Js::default()), Some(text))),
        "toolCalculator" => {
            let mut js = Js::default();
            js.helpers.insert("calculate".to_owned());
            Ok((own("return calculate(query);", js), Some(text)))
        }
        "toolCode" => code(node, text),
        "toolWikipedia" => {
            let url = "=https://en.wikipedia.org/w/api.php?action=query&format=json&generator=search&gsrlimit=3&prop=extracts&exintro=1&explaintext=1&exlimit=3&gsrsearch={{ encodeURIComponent($fromAI('input')) }}";
            let as_http = Node {
                kind: "httpRequest".to_owned(),
                version: 4.2,
                params: json!({ "url": url, "options": {} }),
                ..node.clone()
            };
            Ok((super::http::translate(&as_http)?, Some(text)))
        }
        "toolWorkflow" => {
            let (as_call, schema) = called(node)?;
            Ok((super::called::translate(wf, &as_call, index)?, schema))
        }
        kind if kind == "toolVectorStore" || kind.starts_with("vectorStore") => {
            Ok((super::vectors::tool(wf, at)?, Some(sought())))
        }
        "agentTool" => Ok((super::agents::translate(wf, at, index)?, None)),
        kind if node.package.contains("langchain") => {
            Err(format!("the tool \"{kind}\" has no translation"))
        }
        _ => {
            let node = plain(node);
            Ok((super::of_kind(wf, &node, index)?, None))
        }
    }
}

/// What the tool of a vector store takes.
fn sought() -> Value {
    json!({ "type": "object", "properties": { "input": { "type": "string", "description": "Query to search for. Required" } },
        "required": ["input"], "additionalProperties": false })
}

/// The node a tool stands for: `gmailTool` is the node `gmail`.
fn plain(node: &Node) -> Node {
    let mut params = node.params.clone();
    if let Some(all) = params.as_object_mut() {
        all.remove("toolDescription");
        all.remove("descriptionType");
    }
    let kind = node.kind.strip_suffix("Tool").unwrap_or(&node.kind);
    Node {
        kind: kind.to_owned(),
        params,
        ..node.clone()
    }
}

/// A piece of code of ours or of the author's, whose value is what the model reads.
fn own(body: &str, mut js: Js) -> Made {
    js.scope.insert("query".to_owned());
    let mut code = Code::new("tool", vec![Arg::Block(format!("  {body}"))], js);
    code.others.push(("said", "any"));
    Made {
        shape: Shape::Step(Box::new(code)),
        ..Made::default()
    }
}

fn code(node: &Node, text: Value) -> Result<(Made, Option<Value>), String> {
    if !matches!(node.word("language"), "" | "javaScript") {
        return Err("its code is Python: write it as JavaScript in the step".to_owned());
    }
    let source = match (node.word("jsCode"), node.word("javaScript")) {
        ("", other) => other,
        (code, _) => code,
    };
    let mut js = Js::default();
    let body = js.body(source);
    let mut made = own("", js);
    let given = given_schema(node);
    for code in made.codes_mut() {
        code.args = vec![Arg::Block(body.clone())];
        if given.is_some() {
            code.option("whole", "true");
        }
    }
    Ok((made, Some(given.unwrap_or(text))))
}

/// The schema a tool of code or of a workflow writes down, or the one its example shows.
fn given_schema(node: &Node) -> Option<Value> {
    if !node.is_on("specifyInputSchema") {
        return None;
    }
    let read = |name: &str| serde_json::from_str::<Value>(node.word(name)).ok();
    if node.word("schemaType") == "manual" {
        return read("inputSchema").filter(Value::is_object);
    }
    read("jsonSchemaExample").map(|example| shape(&example))
}

fn shape(example: &Value) -> Value {
    match example {
        Value::Object(all) => {
            let of = |(name, one): (&String, &Value)| (name.clone(), shape(one));
            let names: Vec<&String> = all.keys().collect();
            let fields: Map<String, Value> = all.iter().map(of).collect();
            json!({ "type": "object", "properties": fields, "required": names, "additionalProperties": false })
        }
        Value::Array(list) => {
            json!({ "type": "array", "items": list.first().map(shape).unwrap_or(json!({})) })
        }
        Value::Number(_) => json!({ "type": "number" }),
        Value::Bool(_) => json!({ "type": "boolean" }),
        _ => json!({ "type": "string" }),
    }
}

/// A tool that runs a workflow, as the node that calls one.
fn called(node: &Node) -> Result<(Node, Option<Value>), String> {
    if node.word("source") == "parameter" {
        return Err("the workflow written inside it could not be read".to_owned());
    }
    let from_model = |name: &str| json!(format!("={{{{ $fromAI('{name}') }}}}"));
    let mut fields = Map::new();
    let mut input = None;
    let written = node.param("workflowInputs.value").as_object();
    if let Some(written) = written.filter(|w| !w.is_empty()) {
        fields.extend(written.clone());
    } else if let Some(schema) = given_schema(node) {
        let names = schema["properties"].as_object().into_iter().flatten();
        fields.extend(names.map(|(name, _)| (name.clone(), from_model(name))));
        input = Some(schema);
    } else if node.version < 2.0 {
        fields.insert("query".to_owned(), from_model("query"));
    }
    for one in node.param("fields.values").as_array().into_iter().flatten() {
        let value = [
            "stringValue",
            "numberValue",
            "booleanValue",
            "arrayValue",
            "objectValue",
        ];
        let value = value.iter().map(|k| &one[*k]).find(|v| !v.is_null());
        if let (Some(name), Some(value)) = (one["name"].as_str(), value) {
            fields.insert(name.to_owned(), value.clone());
        }
    }
    if fields.is_empty() {
        // n8n gives such a workflow an item with no fields.
        fields.insert("query".to_owned(), from_model("query"));
    }
    if input.is_none() {
        input = Some(schema(&asked(&Value::Object(fields.clone()))));
    }
    let mut picked = node.param("workflowId").clone();
    if picked.is_string() {
        picked = json!({ "value": picked });
    }
    let as_call = Node {
        kind: "executeWorkflow".to_owned(),
        params: json!({ "workflowId": picked, "workflowInputs": { "value": fields }, "options": {} }),
        ..node.clone()
    };
    Ok((as_call, input))
}

fn address(node: &Node) -> &str {
    let given = [node.word("endpointUrl"), node.word("sseEndpoint")];
    given.into_iter().find(|u| !u.is_empty()).unwrap_or("")
}

/// Whether it was told to speak the first transport of MCP, which the protocol gave up.
fn on_events(node: &Node) -> bool {
    match node.word("serverTransport") {
        "" => node.param("endpointUrl").is_null() && !address(node).is_empty(),
        transport => transport == "sse",
    }
}

fn server(node: &Node) -> Result<Server, String> {
    if node.word("include") == "except" {
        return Err(
            "it offers every tool of the MCP server but some: name the ones it may use in `only`"
                .to_owned(),
        );
    }
    let only = match node.word("include") {
        "selected" => node
            .param("includeTools")
            .as_array()
            .cloned()
            .unwrap_or_default(),
        _ => Vec::new(),
    };
    Ok(Server {
        only: only
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect(),
        connection: slug(&format!("mcp {}", node.name), "mcp"),
    })
}

/// The name the model reads: letters, digits, `_` and `-`.
fn name(node: &Node) -> String {
    let given = match node.kind.as_str() {
        // From these versions on, n8n goes by the step's own name, whatever the field says.
        "toolCode" if node.version >= 1.2 => "",
        "toolWorkflow" if node.version >= 2.2 => "",
        "toolCode" | "toolWorkflow" | "toolVectorStore" => node.word("name"),
        // The community's MCP node: there it is the tool it runs on the server.
        "mcpClient" => "",
        _ => node.word("toolName"),
    };
    let given = if given.is_empty() || given.starts_with('=') {
        &node.name
    } else {
        given
    };
    spelled(given)
}

fn spelled(name: &str) -> String {
    let fits = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    let kept = name.chars().map(|c| if fits(c) { c } else { '_' });
    kept.take(64).collect()
}

/// What the author wrote about the tool, as a text or an expression.
fn given_about(node: &Node) -> &str {
    let given = [node.word("toolDescription"), node.word("description")];
    given
        .into_iter()
        .find(|g| !g.trim().is_empty())
        .unwrap_or("")
}

fn about(node: &Node) -> String {
    let given = given_about(node);
    if node.kind == "toolVectorStore" {
        let name = name(node);
        return format!(
            "Useful for when you need to answer questions about {name}. Whenever you need information about {given} you should ALWAYS use this. Input should be a fully formed question."
        );
    }
    if !given.is_empty() && !given.starts_with('=') {
        return given.to_owned();
    }
    match node.kind.as_str() {
        "toolThink" => return THINK.to_owned(),
        "toolCalculator" => return CALCULATE.to_owned(),
        "toolWikipedia" => return WIKIPEDIA.to_owned(),
        "httpRequestTool" => {
            return "Makes an HTTP request and returns the response data".to_owned();
        }
        _ => {}
    }
    let kind = node.kind.strip_suffix("Tool").unwrap_or(&node.kind);
    let words = [node.word("operation"), node.word("resource")];
    let words: Vec<&str> = words.into_iter().filter(|w| !w.is_empty()).collect();
    format!("{} ({} {kind})", node.name, words.join(" ")).replace("( ", "(")
}

// ------------------------------------------------------------------ what the model fills

/// Every `$fromAI(..)` of a node's fields, each name once.
pub(super) fn asked(params: &Value) -> Vec<Asked> {
    let mut all = Vec::new();
    texts(params, &mut |text| {
        for name in ["$fromAI(", "$fromAi(", "$fromai("] {
            for (at, _) in text.match_indices(name) {
                let Some(one) = read_one(&text[at + name.len()..]) else {
                    continue;
                };
                let known = all.iter_mut().find(|k: &&mut Asked| k.name == one.name);
                match known {
                    Some(known) if known.about.is_empty() => *known = one,
                    Some(_) => {}
                    None => all.push(one),
                }
            }
        }
    });
    all
}

fn texts(value: &Value, each: &mut impl FnMut(&str)) {
    match value {
        Value::String(text) if text.starts_with('=') => each(text),
        Value::Array(list) => list.iter().for_each(|v| texts(v, each)),
        Value::Object(map) => map.values().for_each(|v| texts(v, each)),
        _ => {}
    }
}

/// `'name', 'what it is', 'string', default)`.
fn read_one(source: &str) -> Option<Asked> {
    let mut args = Arguments { left: source }
        .collect::<Vec<Value>>()
        .into_iter();
    let name = args.next()?.as_str()?.to_owned();
    let mut text = || {
        args.next()
            .and_then(|v| v.as_str().map(str::to_owned))
            .unwrap_or_default()
    };
    let (about, kind) = (text(), text());
    Some(Asked {
        name: spelled(&name),
        about,
        kind,
        otherwise: args.next(),
    })
}

/// The values between the brackets of a call, one after the other.
struct Arguments<'a> {
    left: &'a str,
}

impl Iterator for Arguments<'_> {
    type Item = Value;

    fn next(&mut self) -> Option<Value> {
        self.left = self.left.trim_start_matches([' ', '\n', '\t', '\r', ',']);
        let first = self.left.chars().next()?;
        if first == ')' {
            return None;
        }
        if matches!(first, '"' | '\'' | '`') {
            let (text, end) = quoted(&self.left[1..], first)?;
            self.left = &self.left[1 + end..];
            return Some(Value::String(text));
        }
        let end = self.left.find([',', ')'])?;
        let (word, rest) = self.left.split_at(end);
        self.left = rest;
        Some(serde_json::from_str(word.trim()).unwrap_or(Value::Null))
    }
}

/// A text up to its closing quote, and where it ends.
fn quoted(source: &str, quote: char) -> Option<(String, usize)> {
    let mut text = String::new();
    let mut escaped = false;
    for (at, c) in source.char_indices() {
        match c {
            _ if escaped => {
                text.push(match c {
                    'n' => '\n',
                    't' => '\t',
                    other => other,
                });
                escaped = false;
            }
            '\\' => escaped = true,
            c if c == quote => return Some((text, at + 1)),
            c => text.push(c),
        }
    }
    None
}

fn schema(all: &[Asked]) -> Value {
    let of = |one: &Asked| {
        let kind = match one.kind.as_str() {
            "number" => "number",
            "boolean" => "boolean",
            "json" => "object",
            _ => "string",
        };
        let mut field = json!({ "type": kind });
        if !one.about.is_empty() {
            field["description"] = json!(one.about);
        }
        if let Some(value) = one.otherwise.as_ref().filter(|v| !v.is_null()) {
            field["default"] = value.clone();
        }
        (one.name.clone(), field)
    };
    let fields: Map<String, Value> = all.iter().map(of).collect();
    let must = all.iter().filter(|one| one.otherwise.is_none());
    let must: Vec<&String> = must.map(|one| &one.name).collect();
    json!({ "type": "object", "properties": fields, "required": must, "additionalProperties": false })
}

// ------------------------------------------------------------------ the agent's side

/// Whether the tool's steps read the item the agent was working on.
fn reads_item(made: &Made) -> bool {
    let reads = |code: &&Code| code.js.scope.iter().any(|n| OF_ITEM.contains(&n.as_str()));
    made.codes().iter().any(reads)
}

/// A tool in the list the agent gets, as JavaScript.
pub(super) fn offered(wf: &Workflow, at: usize, index: &Index, js: &mut Js) -> String {
    let node = &wf.nodes[at];
    let mut made = translate(wf, at, index);
    for code in made.codes_mut() {
        code.js.find_steps(|name| wf.find(name).is_some(), &[]);
    }
    let workflow = |name: &str| literal(&format!("workflows/{}/{name}@1", wf.slug));
    let tool = made.tool.clone().unwrap_or_default();
    if let Some(server) = tool.server {
        let mut parts = vec![
            format!("from: {}", workflow(&node.slug)),
            format!("call: {}", workflow(&format!("{}-call", node.slug))),
        ];
        if !server.only.is_empty() {
            parts.push(format!("only: {}", json!(server.only)));
        }
        return wrap("{ ", &parts, " }");
    }
    let mut parts = vec![
        format!("workflow: {}", workflow(&node.slug)),
        format!("name: {}", literal(&tool.name)),
    ];
    let about = given_about(node);
    if about.starts_with('=') {
        parts.push(format!("description: {}", js.value(&json!(about))));
    }
    let steps = made.reads();
    let read: Vec<String> = steps
        .iter()
        .filter_map(|name| Some((name, wf.find(name)?)))
        .map(|(name, step)| format!("{}: {}", key(name), literal(&wf.nodes[step].slug)))
        .collect();
    let whole = reads_item(&made);
    if whole || !read.is_empty() {
        js.scope.insert("handed".to_owned());
        js.steps.extend(steps);
        parts.push(format!(
            "with: handed({whole}, {})",
            wrap("{ ", &read, " }")
        ));
    }
    wrap("{ ", &parts, " }")
}

/// Makes the last handler of a tool say what the model reads: its items, without their history.
/// A client of an MCP server reads one text.
pub(super) fn says(made: &mut Made, text: bool) {
    if made.tool.is_none() {
        return;
    }
    if let Some(code) = made.codes_mut().into_iter().last().filter(|_| text) {
        code.option("text", "true");
        code.others.retain(|(name, _)| *name != "said");
        code.others.push(("said", "string"));
        if code.make != "tool" {
            code.option("says", "true");
        }
        return;
    }
    let last = made.codes_mut().into_iter().last();
    if let Some(code) = last.filter(|code| code.make != "tool") {
        code.option("says", "true");
        // What a model answered is a text; everything else says a list.
        let kind = if code.make == "replies" {
            "string"
        } else {
            "array"
        };
        code.others.push(("said", kind));
    }
}

// ------------------------------------------------------------------ its workflow

impl Flow<'_> {
    /// Writes the workflow of every tool of an agent that found a place.
    pub(super) fn tools(&mut self) {
        let mut done = BTreeSet::new();
        loop {
            let next = self.wf.parts.iter().find(|part| {
                part.role == "ai_tool"
                    && self.out.placed.contains(&part.of)
                    && !self.wf.nodes[part.node].disabled
                    && !done.contains(&part.node)
                    && self.made[part.node].tool.is_some()
            });
            let Some(at) = next.map(|part| part.node) else {
                return;
            };
            done.insert(at);
            self.tool(at);
        }
    }

    fn tool(&mut self, at: usize) {
        let Some(tool) = self.made[at].tool.clone() else {
            return;
        };
        let slug = self.slug(at).to_owned();
        self.out.placed.insert(at);
        if let Some(server) = tool.server {
            return self.server(&slug, &tool.about, &server);
        }
        let fields = tool.input["properties"]
            .as_object()
            .cloned()
            .unwrap_or_default();
        let of = |name: &String| (name.clone(), json!(format!("${{request.body.{name}}}")));
        let ai: Map<String, Value> = fields.keys().map(of).collect();
        let mut space = Space {
            ai: Some(Value::Object(ai)),
            ..Space::default()
        };
        let mut given = BTreeMap::new();
        for step in self.made[at].reads().iter().filter_map(|n| self.wf.find(n)) {
            let name = self.slug(step).to_owned();
            space
                .named
                .insert(step, json!(format!("${{request.body.nodes.{name}}}")));
            given.insert("nodes", json!({ "type": "object" }));
        }
        let whole = reads_item(&self.made[at]) && self.wf.served_by(at).is_none();
        let items = if whole {
            given.insert("items", json!({ "type": "array" }));
            "${request.body.items}".to_owned()
        } else {
            space
                .entries
                .push(json!({ "name": "asked", "node": "data/map@1",
                "inputs": { "items": [{ "json": {} }] } }));
            "${asked.items}".to_owned()
        };
        self.put(at, vec![vec![items]], &mut space);
        let mut input = tool.input;
        for (name, kind) in given {
            input["properties"][name] = kind;
        }
        let said = json!(format!("${{{slug}.said}}"));
        if let Some(server) = self.wf.served_by(at) {
            if let Some(all) = input.as_object_mut() {
                all.remove("additionalProperties"); // n8n's server lets a client send more
            }
            let trigger = json!({ "mcp": {
                "tool": tool.name, "description": tool.about, "body": input,
                "server": server_name(self.wf, server)
            } });
            let result = Some(json!({ "$http": { "rawText": said } }));
            self.write(&slug, &tool.about, Some(trigger), space.entries, result);
            return;
        }
        self.write(&slug, &tool.about, None, space.entries, Some(said));
        if let Some(file) = self.out.workflows.get_mut(&slug) {
            file["input"] = input;
        }
    }

    /// The two workflows of an MCP server: what it offers, and one call.
    fn server(&mut self, slug: &str, about: &str, server: &Server) {
        let connect = json!({ "mcp": server.connection });
        let listed = json!({ "name": "listed", "node": "mcp/list-tools@1", "connect": connect });
        let tools = Some(json!({ "tools": "${listed.tools}" }));
        self.write(
            slug,
            &format!("The tools of an MCP server. {about}"),
            None,
            vec![listed],
            tools,
        );
        let called = json!({ "name": "called", "node": "mcp/call-tool@1", "connect": connect,
            "inputs": { "name": "${request.body.name}", "arguments": "${request.body.arguments}" } });
        let refused = json!({ "fail": "call_failed", "message": "${called.text}", "if": "${called.isError} == true" });
        let result = Some(json!({ "text": "${called.text}" }));
        let steps = vec![called, refused];
        self.write(
            &format!("{slug}-call"),
            "Runs one tool of an MCP server.",
            None,
            steps,
            result,
        );
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn what_the_model_fills_is_read_from_the_expressions() {
        let params = json!({
            "url": "=https://a.co/{{ $fromAI(\"the id\", 'It\\'s the id, (a number)', 'number') }}",
            "body": { "text": "={{ /*n8n-auto-generated-fromAI-override*/ $fromAI('Text', ``, 'string') }}" },
            "more": ["={{ $fromAI('n', '', 'number', 3) + $fromAI('Text') }}"],
            "plain": "$fromAI('never')"
        });
        let all = asked(&params);
        let names: Vec<&str> = all.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["Text", "n", "the_id"]);
        assert_eq!(all[2].about, "It's the id, (a number)");
        let schema = schema(&all);
        assert_eq!(schema["required"], json!(["Text", "the_id"]));
        assert_eq!(
            schema["properties"]["n"],
            json!({ "type": "number", "default": 3 })
        );
    }
}
