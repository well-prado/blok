//! An agent with tools or a memory becomes a step that calls `workflows/agents/answer@1`, of the
//! block `@blok/agent`: each tool is a workflow (tools.rs) and the conversation is kept in the
//! project's database.
use super::ai::{MODELS, messages, model, model_name, parsed};
use super::called::Index;
use super::export::{Node, OnError, Workflow};
use super::js::{Js, literal, wrap};
use super::made::{Arg, Call, Code, Made, with_params};
use super::service::{helpers, results, service};

pub(super) const ANSWER: &str = "workflows/agents/answer@1";

/// The Nodes of the block, whose errors reach the step that asks.
pub(super) const INSIDE: &[&str] = &[
    "agents/setup@1",
    "agents/open@1",
    "agents/start@1",
    "agents/begin@1",
    "agents/keep@1",
    "agents/settle@1",
    "agents/allow@1",
    "agents/decide@1",
    "agents/heard@1",
    "agents/end@1",
    "workflow/describe@1",
    "run/start@1",
    "ai/cost@1",
    "validate/schema@1",
    "realtime/publish@1",
];

/// The providers `@blok/agent` can be added with.
const PROVIDERS: &[&str] = &[
    "openai",
    "anthropic",
    "gemini",
    "openrouter",
    "groq",
    "mistral",
    "deepseek",
    "xai",
    "azure-openai",
    "ollama",
];

const FIELDS: &[&str] = &[
    "agent",
    "conversation",
    "text",
    "instructions",
    "model",
    "tools",
    "maxTurns",
    "memory",
    "maxTokens",
];

/// The model an agent answers through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Provider {
    pub name: &'static str,
    pub node: &'static str,
}

pub(super) fn translate(wf: &Workflow, at: usize, index: &Index) -> Result<Made, String> {
    let node = &wf.nodes[at];
    let parts = wf.parts_of(at);
    let of = |role: &str| parts.get(role).cloned().unwrap_or_default();
    let models = of("ai_languageModel");
    let first = models.first().ok_or("no model hangs from it")?;
    let model = model(&wf.nodes[*first])?;
    if !PROVIDERS.contains(&model.handle) {
        return Err(format!(
            "@blok/agent has no provider \"{}\" yet",
            model.handle
        ));
    }
    let mut js = Js::default();
    let mut review = Vec::new();
    let mut given = vec![
        format!("agent: {}", literal(&format!("{}/{}", wf.slug, node.slug))),
        format!("model: {}", model_name(model.of, &mut js, &mut review)),
        format!(
            "messages: {}",
            wrap("[", &messages(node, &mut js, "")?, "]")
        ),
    ];
    if let Some(memory) = of("ai_memory").first() {
        given.extend(remembered(&wf.nodes[*memory], &mut js, &mut review)?);
    }
    let wrapped = match of("ai_outputParser").first() {
        Some(parser) => {
            let (schema, wrapped) = parsed(wf, *parser, &mut js)?;
            let schema = schema.ok_or("its answer has no schema")?;
            given.push(format!("schema: {schema}"));
            review.push(
                "the shape of the answer is asked for in words, in the agent's instructions"
                    .to_owned(),
            );
            Some(wrapped)
        }
        None => None,
    };
    let tools = of("ai_tool");
    if !tools.is_empty() {
        let all = tools
            .iter()
            .map(|t| super::tools::offered(wf, *t, index, &mut js));
        let all: Vec<String> = all.collect();
        given.push(format!("tools: {}", wrap("[", &all, "]")));
    }
    limits(node, model.of, &mut given, &mut js);
    notes(node, model.of, models.len(), !tools.is_empty(), &mut review);
    js.helpers.insert("asking".to_owned());
    let made = step(node, &wrap("{ ", &given, " }"), js, wrapped);
    Ok(Made {
        became: ANSWER.to_owned(),
        review,
        agent: Some(Provider {
            name: model.handle,
            node: model.node,
        }),
        ..made
    })
}

fn step(node: &Node, given: &str, js: Js, wrapped: Option<bool>) -> Made {
    // An error that goes on needs a run of its own: a step whose workflow has an undo has no catch.
    let apart = node.on_error != OnError::Stop;
    let call = if apart {
        format!(
            "{{ call: {{ workflow: {}, input: asking(p), wait: true }} }}",
            literal(ANSWER)
        )
    } else {
        "{ call: asking(p) }".to_owned()
    };
    let prepare = Code::new("prepare", vec![Arg::Block(with_params(given, &call))], js);
    let out = if apart { "out.output" } else { "out" };
    let text = match wrapped {
        Some(wrapped) => format!("({{ output: answered({{ text: spoken({out}) }}, {wrapped}) }})"),
        None => format!("({{ output: spoken({out}) }})"),
    };
    let mut after = Js::default();
    after.ours(&text, &helpers());
    let fields: &[&str] = if apart {
        &["workflow", "input", "wait"]
    } else {
        FIELDS
    };
    let call = Call {
        node: if apart { "run/start@1" } else { ANSWER }.to_owned(),
        fields: fields.iter().map(|f| (*f).to_owned()).collect(),
        retries: node.retries,
        ..Call::default()
    };
    service(prepare, call, results(text, after))
}

/// The conversation: its key, and how many exchanges the model reads.
fn remembered(memory: &Node, js: &mut Js, review: &mut Vec<String>) -> Result<Vec<String>, String> {
    if !memory.kind.starts_with("memory") || memory.kind == "memoryManager" {
        return Err(format!("the memory \"{}\"", memory.kind));
    }
    if memory.kind != "memoryBufferWindow" {
        review.push("the conversations kept until now stay where n8n put them: here each one starts again, in the project's database".to_owned());
    }
    let own = memory.param("sessionKey");
    let own = Some(own).filter(|k| !k.is_null() && memory.word("sessionIdType") != "fromInput");
    let key = match own {
        Some(own) => js.value(own),
        None => js.value(&serde_json::json!("={{ $json.sessionId }}")),
    };
    let window = memory.param("contextWindowLength");
    let window = if window.is_null() {
        "5".to_owned()
    } else {
        js.value(window)
    };
    Ok(vec![format!("session: {key}"), format!("window: {window}")])
}

fn limits(node: &Node, model: &Node, given: &mut Vec<String>, js: &mut Js) {
    let turns = node.param("options.maxIterations");
    if !turns.is_null() {
        given.push(format!("maxTurns: {}", js.value(turns)));
    }
    let names = ["maxTokens", "maxOutputTokens", "maxTokensToSample"];
    let tokens = names
        .iter()
        .map(|name| model.param(&format!("options.{name}")));
    if let Some(tokens) = tokens.into_iter().find(|v| !v.is_null() && **v != -1) {
        given.push(format!("maxTokens: {}", js.value(tokens)));
    }
}

fn notes(node: &Node, model: &Node, models: usize, tools: bool, review: &mut Vec<String>) {
    if models > 1 {
        review.push("the second model, for when the first one fails, was left out".to_owned());
    }
    if tools {
        review.push("each tool is a run of its own: run it with `blokctl serve --workers`, and a route that waits for the agent answers 202 with the run's id".to_owned());
    }
    let left = [
        (
            "returnIntermediateSteps",
            "the steps between, which blok_agent_calls keeps",
        ),
        ("passthroughBinaryImages", "the images of the item"),
    ];
    for (option, what) in left {
        if node.is_on(&format!("options.{option}")) {
            review.push(format!("not carried over: {what}"));
        }
    }
    if !model.param("options.temperature").is_null() {
        review.push("not carried over: the model's temperature".to_owned());
    }
}

/// Whether a part has its work done by the agent it hangs from.
pub(super) fn is_carried(kind: &str) -> bool {
    kind.starts_with("memory") || MODELS.iter().any(|(k, ..)| *k == kind)
}
