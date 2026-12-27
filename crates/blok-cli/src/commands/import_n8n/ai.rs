//! The steps that ask a model. n8n hangs the model, the shape of the answer, the memory and the
//! tools on them; here the model and the shape join the step, which calls one chat Node of the
//! catalog. One with a memory or tools is an agent (agents.rs).
use serde_json::Value;

use super::called::Index;
use super::export::{Node, Workflow};
use super::js::{Js, literal, wrap};
use super::made::{Arg, Call, Code, Made, after as then};
use super::service::{given, helpers, picked, results, service};

/// n8n's model part or node, the catalog's Node and its connection.
pub(super) const MODELS: &[(&str, &str, &str)] = &[
    ("lmChatOpenAi", "openai/chat@1", "openai"),
    ("openAi", "openai/chat@1", "openai"),
    ("lmChatGoogleGemini", "gemini/generate@1", "gemini"),
    ("googleGemini", "gemini/generate@1", "gemini"),
    ("lmChatAnthropic", "anthropic/message@2", "anthropic"),
    ("anthropic", "anthropic/message@2", "anthropic"),
    ("lmChatOpenRouter", "openrouter/chat@1", "openrouter"),
    ("lmChatGroq", "groq/chat@1", "groq"),
    ("lmChatMistralCloud", "mistral/chat@1", "mistral"),
    ("lmChatDeepSeek", "deepseek/chat@1", "deepseek"),
    ("lmChatOllama", "ollama/chat@1", "ollama"),
    ("lmOllama", "ollama/chat@1", "ollama"),
    ("lmChatAzureOpenAi", "azure-openai/chat@1", "azure-openai"),
    ("lmChatXAiGrok", "xai/chat@1", "xai"),
    (
        "lmChatVercelAiGateway",
        "vercel-ai-gateway/chat@1",
        "vercel-ai-gateway",
    ),
];

/// The most tokens Claude may write when the workflow does not say: its Node always wants one.
const MAX_TOKENS: &str = "4096";

pub(super) fn translate(wf: &Workflow, at: usize, index: &Index) -> Option<Result<Made, String>> {
    let node = &wf.nodes[at];
    if !node.package.contains("langchain") {
        return None;
    }
    Some(match node.kind.as_str() {
        "agent" if has(wf, at, "ai_tool") || has(wf, at, "ai_memory") => {
            super::agents::translate(wf, at, index)
        }
        "chainLlm" | "agent" | "informationExtractor" => chain(wf, at),
        "textClassifier" | "sentimentAnalysis" | "chainSummarization" => {
            return super::sorts::translate(wf, at);
        }
        "openAi" if matches!(node.word("resource"), "image" | "audio") => return None,
        "googleGemini" if !matches!(node.word("resource"), "" | "text") => return None,
        "openAi" | "googleGemini" | "anthropic" => alone(node),
        _ => return None,
    })
}

fn has(wf: &Workflow, at: usize, role: &str) -> bool {
    wf.parts_of(at).contains_key(role)
}

/// Whether a part has its work done by the step it hangs from.
pub(super) fn is_carried(kind: &str) -> bool {
    MODELS.iter().any(|(k, ..)| *k == kind)
        || matches!(
            kind,
            "outputParserStructured" | "outputParserAutofixing" | "outputParserItemList"
        )
}

/// What the call needs, as JavaScript.
#[derive(Default)]
pub(super) struct Ask {
    pub messages: Vec<String>,
    pub schema: Option<String>,
    /// What the step after the call reads of the item, and statements that come first.
    pub keep: Option<String>,
    pub first: Option<String>,
}

pub(super) struct Model<'a> {
    pub node: &'static str,
    pub handle: &'static str,
    pub of: &'a Node,
}

pub(super) fn model(node: &Node) -> Result<Model<'_>, String> {
    let found = MODELS.iter().find(|(kind, ..)| *kind == node.kind);
    let (_, name, handle) =
        found.ok_or_else(|| format!("the model \"{}\" has no Node in the catalog", node.kind))?;
    Ok(Model {
        node: name,
        handle,
        of: node,
    })
}

fn chain(wf: &Workflow, at: usize) -> Result<Made, String> {
    let node = &wf.nodes[at];
    let parts = wf.parts_of(at);
    let models = parts.get("ai_languageModel");
    let first = models
        .and_then(|m| m.first())
        .ok_or("no model hangs from it")?;
    let model = model(&wf.nodes[*first])?;
    let mut review = Vec::new();
    if models.is_some_and(|m| m.len() > 1) {
        review.push("the second model, for when the first one fails, was left out".to_owned());
    }
    let mut js = Js::default();
    let parser = parts.get("ai_outputParser").and_then(|p| p.first());
    let listed = parser
        .map(|at| &wf.nodes[*at])
        .filter(|parser| parser.kind == "outputParserItemList");
    let (schema, wrapped) = if listed.is_some() {
        (None, false)
    } else if node.kind == "informationExtractor" {
        extracted(node, &mut js)?
    } else {
        match parser {
            Some(parser) => parsed(wf, *parser, &mut js)?,
            None => (None, false),
        }
    };
    let mut messages = messages(node, &mut js, model.handle)?;
    let list = listed.map(|parser| listing(parser, &mut messages, &mut js));
    let ask = Ask {
        messages,
        schema,
        ..Ask::default()
    };
    let text = match (ask.schema.is_some(), node.kind.as_str()) {
        _ if list.is_some() => list.unwrap_or_default(),
        (true, _) => format!("({{ output: answered(out, {wrapped}) }})"),
        (false, "chainLlm") => "({ text: out.text })".to_owned(),
        (false, _) => "({ output: out.text })".to_owned(),
    };
    Ok(asked(node, &model, &ask, js, text, review))
}

pub(super) fn asked(
    node: &Node,
    model: &Model<'_>,
    ask: &Ask,
    mut js: Js,
    items: String,
    mut review: Vec<String>,
) -> Made {
    let mut parts = vec![
        format!("model: {}", model_name(model.of, &mut js, &mut review)),
        format!("...conversation({})", wrap("[", &ask.messages, "]")),
    ];
    let mut fields = vec!["model", "messages", "system"];
    let limits = ["maxTokens", "maxOutputTokens", "maxTokensToSample"];
    let limit = limits
        .iter()
        .map(|name| model.of.param(&format!("options.{name}")))
        .find(|v| !v.is_null() && **v != -1);
    match limit {
        Some(limit) => parts.push(format!("maxTokens: {}", js.value(limit))),
        None if model.handle == "anthropic" => parts.push(format!("maxTokens: {MAX_TOKENS}")),
        None => {}
    }
    if limit.is_some() || model.handle == "anthropic" {
        fields.push("maxTokens");
    }
    if !model.of.param("options.temperature").is_null() {
        let heat = js.value(model.of.param("options.temperature"));
        parts.push(format!("temperature: {heat}"));
        fields.push("temperature");
    }
    if let Some(schema) = &ask.schema {
        parts.push(format!("schema: {schema}"));
        fields.push("schema");
    }
    js.ours("conversation(1)", &helpers());
    if let Some(keep) = &ask.keep {
        js.ours(keep, &helpers());
    }
    let body = given(&wrap("{ ", &parts, " }"), ask.keep.as_deref());
    let arg = match &ask.first {
        Some(first) => Arg::Block(then(first, &body)),
        None => Arg::Scoped(body),
    };
    let prepare = Code::new("prepare", vec![arg], js);
    let mut after = Js::default();
    after.ours(&items, &helpers());
    let call = Call {
        node: model.node.to_owned(),
        fields: fields.into_iter().map(str::to_owned).collect(),
        connect: vec![(model.handle.to_owned(), model.handle.to_owned())],
        retries: node.retries,
        catches: false,
        ..Call::default()
    };
    Made {
        became: model.node.to_owned(),
        review,
        ..service(prepare, call, results(items, after))
    }
}

pub(super) fn model_name(node: &Node, js: &mut Js, review: &mut Vec<String>) -> String {
    let given = ["modelId", "model", "modelName"]
        .iter()
        .map(|name| node.param(name))
        .find(|v| !v.is_null());
    let Some(given) = given else {
        let default = if node.kind.contains("Gemini") {
            "gemini-2.5-flash"
        } else if node.kind.contains("Ollama") {
            "llama3.2"
        } else {
            "gpt-4o-mini"
        };
        review.push(format!(
            "the workflow does not say its model: \"{default}\" was written, choose yours"
        ));
        return literal(default);
    };
    let given = if given["__rl"] == Value::Bool(true) {
        &given["value"]
    } else {
        given
    };
    if let Some(name) = given.as_str().and_then(|s| s.strip_prefix("models/")) {
        return literal(name);
    }
    picked("model", &serde_json::json!({ "value": given }), js, review)
}

fn message(role: &str, content: &str) -> String {
    format!("{{ role: {}, content: {content} }}", literal(role))
}

/// Asks for a list as one text, and says how its items are read from the answer.
fn listing(parser: &Node, messages: &mut Vec<String>, js: &mut Js) -> String {
    let separator = parser.param("options.separator").as_str();
    let separator = literal(&separator.unwrap_or("\n").replace("\\n", "\n"));
    let count = parser.param("options.numberOfItems").as_i64().unwrap_or(3);
    js.ours("asList(1)", &helpers());
    messages.push(message("user", &format!("asList({separator}, {count})")));
    format!("itemsOf(out.text, {separator}, {count})")
}

/// An image among the messages of a chain, as the model's provider writes it.
fn pictured(one: &Value, js: &mut Js, provider: &str) -> Result<String, String> {
    if matches!(provider, "" | "ollama") {
        return Err("it sends an image to a model whose Node takes only texts".to_owned());
    }
    js.ours("image(1)", &helpers());
    let given = if one["messageType"] == "imageUrl" {
        js.value(&one["imageUrl"])
    } else {
        js.ours("file(1)", &helpers());
        js.scope.insert("$binary".to_owned());
        let name = one["binaryImageDataKey"].as_str().unwrap_or("data");
        format!(
            "file($binary, {})",
            js.value(&Value::String(name.to_owned()))
        )
    };
    let detail = match one["imageDetail"].as_str() {
        Some(detail) => format!(", {}", literal(detail)),
        None => String::new(),
    };
    Ok(format!(
        "{{ parts: [image({}, {given}{detail})] }}",
        literal(provider)
    ))
}

/// The messages of a chain, an agent or an extractor, in order.
pub(super) fn messages(node: &Node, js: &mut Js, provider: &str) -> Result<Vec<String>, String> {
    let mut all = Vec::new();
    if node.kind == "informationExtractor" {
        let system = match node.param("options.systemPromptTemplate") {
            Value::Null => literal(
                "Take from the text only what the schema asks for. Leave out what the text does not say.",
            ),
            given => js.value(given),
        };
        all.push(message("system", &system));
        all.push(message("user", &js.value(node.param("text"))));
        return Ok(all);
    }
    let system = node.param("options.systemMessage");
    if !system.is_null() {
        all.push(message("system", &js.value(system)));
    }
    let list = node.param("messages.messageValues").as_array();
    for one in list.into_iter().flatten() {
        if one["messageType"].as_str().is_some_and(|t| t != "text") {
            all.push(pictured(one, js, provider)?);
            continue;
        }
        let role = match one["type"].as_str() {
            Some("HumanMessagePromptTemplate") => "user",
            Some("AIMessagePromptTemplate") => "assistant",
            _ => "system",
        };
        all.push(message(role, &js.value(&one["message"])));
    }
    let own = [node.param("text"), node.param("prompt")];
    let asked = own.into_iter().find(|v| !v.is_null());
    let question = match asked {
        Some(text) if !matches!(node.word("promptType"), "auto" | "guardrails") => js.value(text),
        _ => js.value(&Value::String("={{ $json.chatInput }}".to_owned())),
    };
    all.push(message("user", &question));
    if node.is_on("options.passthroughBinaryImages") && !matches!(provider, "" | "ollama") {
        js.ours("images(1)", &helpers());
        js.scope.insert("$binary".to_owned());
        all.push(format!(
            "{{ parts: images({}, $binary) }}",
            literal(provider)
        ));
    }
    Ok(all)
}

/// The schema, and whether the answer is a list or a single value, kept inside an object.
pub(super) type Shape = (Option<String>, bool);

/// The schema of a structured answer.
pub(super) fn parsed(wf: &Workflow, parser: usize, js: &mut Js) -> Result<Shape, String> {
    let node = &wf.nodes[parser];
    match node.kind.as_str() {
        "outputParserAutofixing" => {
            let parts = wf.parts_of(parser);
            let inner = parts.get("ai_outputParser").and_then(|p| p.first());
            let inner = inner.ok_or("its answer's fixer has no schema")?;
            parsed(wf, *inner, js)
        }
        "outputParserStructured" => Ok(schema(node, js)),
        other => Err(format!("the shape of the answer comes from \"{other}\"")),
    }
}

fn schema(node: &Node, js: &mut Js) -> Shape {
    let manual = [node.param("inputSchema"), node.param("jsonSchema")];
    let by_hand = node.word("schemaType") == "manual" || node.version < 1.2;
    let given = if by_hand {
        manual.into_iter().find(|v| !v.is_null())
    } else {
        None
    };
    let given = given.unwrap_or(node.param("jsonSchemaExample"));
    let text = given.as_str().unwrap_or_default();
    let read: Value = serde_json::from_str(text).unwrap_or_default();
    let code = js.value(given);
    js.ours("inside(1)", &helpers());
    if by_hand {
        let list = read["type"].is_string() && read["type"] != "object";
        return (Some(format!("inside({code})")), list);
    }
    js.ours("shape(1)", &helpers());
    let list = !read.is_null() && !read.is_object();
    (Some(format!("inside(shape({code}))")), list)
}

fn extracted(node: &Node, js: &mut Js) -> Result<Shape, String> {
    let listed = node.param("attributes.attributes").as_array();
    if let (Some(all), "" | "fromAttributes") = (listed, node.word("schemaType")) {
        let mut parts = Vec::new();
        for one in all {
            let kind = match one["type"].as_str() {
                Some("number") => "number",
                Some("boolean") => "boolean",
                _ => "string",
            };
            let about = js.value(&one["description"]);
            let name = super::js::key(one["name"].as_str().unwrap_or_default());
            parts.push(format!(
                "{name}: {{ type: {}, description: {about} }}",
                literal(kind)
            ));
        }
        let fields = wrap("{ ", &parts, " }");
        let schema =
            format!("{{ type: \"object\", properties: {fields}, additionalProperties: false }}");
        return Ok((Some(schema), false));
    }
    let shape = schema(node, js);
    if shape.0.as_deref() == Some("inside(shape(null))") {
        return Err("it does not say what to take from the text".to_owned());
    }
    Ok(shape)
}

/// The messages such a node sends.
fn said(node: &Node, js: &mut Js) -> Result<Vec<String>, String> {
    let mut all = Vec::new();
    let of = [
        node.param("messages.values"),
        node.param("responses.values"),
    ];
    for one in of.iter().filter_map(|v| v.as_array()).flatten() {
        if one["type"].as_str().is_some_and(|t| t != "text") {
            return Err("it sends a file or an image to the model".to_owned());
        }
        let role = match one["role"].as_str() {
            Some("system") => "system",
            Some("assistant" | "model") => "assistant",
            _ => "user",
        };
        all.push(message(role, &js.value(&one["content"])));
    }
    let system = node.param("options.systemMessage");
    let system = [
        system,
        node.param("options.system"),
        node.param("options.instructions"),
    ]
    .into_iter()
    .find(|v| !v.is_null());
    if let Some(system) = system {
        all.push(message("system", &js.value(system)));
    }
    Ok(all)
}

/// A node that asks a model by itself.
fn alone(node: &Node) -> Result<Made, String> {
    let words = (node.word("resource"), node.word("operation"));
    if !matches!(words, ("" | "text", "" | "message" | "response")) {
        return Err(format!(
            "the operation \"{} {}\" of {}",
            words.0, words.1, node.kind
        ));
    }
    if node
        .param("builtInTools")
        .as_object()
        .is_some_and(|t| !t.is_empty())
    {
        return Err("it lets the model use the provider's own tools".to_owned());
    }
    let mut js = Js::default();
    let all = said(node, &mut js)?;
    let mut review = Vec::new();
    let as_json = node.is_on("jsonOutput")
        || node.word("options.textFormat.textOptions.type") == "json_object";
    if as_json {
        review.push("it asks for JSON in words: a schema on the step makes it sure".to_owned());
    }
    let text = if as_json { "answered(out)" } else { "out.text" };
    let ask = Ask {
        messages: all,
        ..Ask::default()
    };
    let model = model(node)?;
    let items = match node.kind.as_str() {
        "googleGemini" => format!(
            "({{ content: {{ parts: [{{ text: {} }}], role: \"model\" }}, finishReason: \"STOP\", index: 0 }})",
            if as_json {
                "JSON.stringify(answered(out))"
            } else {
                text
            }
        ),
        "anthropic" => format!("({{ content: [{{ type: \"text\", text: {text} }}] }})"),
        _ if node.version >= 2.0 => format!(
            "({{ output: [{{ type: \"message\", role: \"assistant\", status: \"completed\", content: [{{ type: \"output_text\", text: {text} }}] }}] }})"
        ),
        _ => format!(
            "({{ index: 0, message: {{ role: \"assistant\", content: {text} }}, finish_reason: \"stop\" }})"
        ),
    };
    Ok(asked(node, &model, &ask, js, items, review))
}
