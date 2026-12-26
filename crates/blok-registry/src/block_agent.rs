//! `@blok/agent` (BLOK-419): an AI agent as a workflow step. Its sources are `blocks/agent/`.

use std::collections::BTreeMap;

use crate::layer2::{BlockFile, BlockTemplate};

/// The providers an agent can be added with, and the catalog node each one's model answers
/// through: every one implements `llm/chat@1`, so the step that calls it is the same.
const MODELS: [(&str, &str); 12] = [
    ("openai", "openai/chat@1"),
    ("anthropic", "anthropic/message@2"),
    ("gemini", "gemini/generate@1"),
    ("openrouter", "openrouter/chat@1"),
    ("groq", "groq/chat@1"),
    ("mistral", "mistral/chat@1"),
    ("deepseek", "deepseek/chat@1"),
    ("xai", "xai/chat@1"),
    ("qwen", "qwen/chat@1"),
    ("azure-openai", "azure-openai/chat@1"),
    ("bedrock", "bedrock/chat@1"),
    ("ollama", "ollama/chat@1"),
];

/// The workflow whose step `reply` calls the model.
const TURN: &str = "workflows/v1/agents/turn/turn.json";

macro_rules! agent_files {
    ($($path:literal),* $(,)?) => {
        [$(($path, include_str!(concat!("../blocks/agent/", $path)))),*]
    };
}

pub(crate) fn template(version: &str) -> BlockTemplate {
    let files = agent_files![
        "migrations/blok_agent.sql",
        "nodes/v1/agents/allow/allow.contract.json",
        "nodes/v1/agents/allow/allow.mjs",
        "nodes/v1/agents/allow/allow.test.json",
        "nodes/v1/agents/begin/begin.contract.json",
        "nodes/v1/agents/begin/begin.mjs",
        "nodes/v1/agents/begin/begin.test.json",
        "nodes/v1/agents/decide/decide.contract.json",
        "nodes/v1/agents/decide/decide.mjs",
        "nodes/v1/agents/decide/decide.test.json",
        "nodes/v1/agents/end/end.contract.json",
        "nodes/v1/agents/end/end.mjs",
        "nodes/v1/agents/end/end.test.json",
        "nodes/v1/agents/heard/heard.contract.json",
        "nodes/v1/agents/heard/heard.mjs",
        "nodes/v1/agents/heard/heard.test.json",
        "nodes/v1/agents/keep/keep.contract.json",
        "nodes/v1/agents/keep/keep.mjs",
        "nodes/v1/agents/keep/keep.test.json",
        "nodes/v1/agents/lib/lib.mjs",
        "nodes/v1/agents/lib/module.json",
        "nodes/v1/agents/open/open.contract.json",
        "nodes/v1/agents/open/open.mjs",
        "nodes/v1/agents/open/open.test.json",
        "nodes/v1/agents/settle/settle.contract.json",
        "nodes/v1/agents/settle/settle.mjs",
        "nodes/v1/agents/settle/settle.test.json",
        "nodes/v1/agents/setup/setup.contract.json",
        "nodes/v1/agents/setup/setup.mjs",
        "nodes/v1/agents/setup/setup.test.json",
        "nodes/v1/agents/start/start.contract.json",
        "nodes/v1/agents/start/start.mjs",
        "nodes/v1/agents/start/start.test.json",
        "queries/agents/conversation.sql",
        "queries/agents/forget-answers.sql",
        "queries/agents/forget-calls.sql",
        "queries/agents/forget-messages.sql",
        "queries/agents/forget.sql",
        "queries/agents/messages.sql",
        "queries/agents/waiting.sql",
        "workflows/v1/agents/answer/answer.json",
        "workflows/v1/agents/call/call.json",
        "workflows/v1/agents/conversation/conversation.json",
        "workflows/v1/agents/forget/forget.json",
        "workflows/v1/agents/turn/turn.json",
    ];
    let file = |path: &str, content: String| BlockFile {
        relative_path: path.to_owned(),
        content,
    };
    let turns = files.iter().find(|(path, _)| *path == TURN);
    let turn = turns.map_or("", |(_, text)| text);
    let adapter_files: BTreeMap<String, Vec<BlockFile>> = MODELS
        .iter()
        .map(|(adapter, node)| {
            let of_adapter = file(TURN, turn.replace("{{MODEL}}", node));
            ((*adapter).to_owned(), vec![of_adapter])
        })
        .collect();
    BlockTemplate {
        name: "@blok/agent".to_owned(),
        slug: "agent".to_owned(),
        version: version.to_owned(),
        description: "An AI agent as a workflow step: its tools are a list of the project's workflows, each one free or waiting for a person's approval (@blok/approvals), with a limit of turns and of cost, guards on what goes in and out, memory in the project database and a trail of every tool. The model is a catalog connector: blokctl add connector <adapter>.".to_owned(),
        supported_adapters: MODELS.iter().map(|(name, _)| (*name).to_owned()).collect(),
        required_runtimes: vec!["runtime.nodejs".to_owned(), "runtime.bun".to_owned()],
        files: files
            .iter()
            .map(|(path, content)| file(path, (*content).to_owned()))
            .collect(),
        adapter_files,
        feature_files: BTreeMap::new(),
    }
}
