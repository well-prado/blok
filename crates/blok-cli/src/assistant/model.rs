//! One conversation with the person's model, over the two APIs most models are asked with. The key
//! goes in a header to the address it was given for, and in no message.

use std::time::Duration;

use blok_domain::{BlokError, ErrorCategory};
use blok_engine::releases::once_read;
use blok_server::OutboundGuard;
use serde::Serialize;
use serde_json::{Value, json};

use super::account::{Kept, Provider};
use super::{NODE, refused};

/// The most one answer may write.
const MAX_TOKENS: u32 = 16_000;
/// The longest answer read, in bytes.
const MAX_BODY: usize = 512 << 10;
/// What an answer may take once read: a short text of many brackets takes far more than its size.
const MAX_READ: usize = 8 << 20;
const ONE_ANSWER: Duration = Duration::from_mins(3);
const TOO_LONG: &str = "The model's answer is too long.";
const UNREACHED: &str = "The model's address could not be reached.";
const CLAUDE_API: &str = "2026-10-21";

/// A tool the model asks to use.
#[derive(Debug)]
pub(super) struct Call {
    pub id: String,
    pub name: String,
    /// `Err` holds what it wrote instead of JSON.
    pub input: Result<Value, String>,
}

/// What a tool answered.
pub(super) struct Done {
    pub id: String,
    pub text: String,
    pub is_error: bool,
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub(super) struct Usage {
    pub input: u64,
    pub output: u64,
}

#[derive(Debug, Default)]
pub(super) struct Turn {
    pub said: String,
    pub calls: Vec<Call>,
}

pub(super) struct Chat<'a> {
    account: &'a Kept,
    client: reqwest::Client,
    /// What keeps a server's own network out of reach; `None` on the person's computer.
    reaches: Option<OutboundGuard>,
    system: String,
    tools: Value,
    messages: Vec<Value>,
    pub used: Usage,
}

impl<'a> Chat<'a> {
    /// `tools` are `{ name, description, input_schema }`.
    pub(super) fn new(
        account: &'a Kept,
        reaches: Option<OutboundGuard>,
        system: String,
        tools: &[Value],
        first: &str,
    ) -> Result<Self, BlokError> {
        let client = reqwest::Client::builder();
        let client = match &reaches {
            Some(guard) => guard.over(client),
            None => client,
        };
        // A redirect would carry the key to an address the person did not name.
        let client = client
            .timeout(ONE_ANSWER)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(|e| BlokError::unexpected(e.to_string(), NODE))?;
        let (tools, messages) = match account.provider {
            Provider::Anthropic => (json!(tools), Vec::new()),
            Provider::OpenAi => {
                let tools = tools.iter().map(|tool| {
                    json!({ "type": "function", "function": { "name": tool["name"],
                        "description": tool["description"], "parameters": tool["input_schema"] } })
                });
                let system = json!({ "role": "system", "content": system });
                (tools.collect(), vec![system])
            }
        };
        let mut chat = Self {
            account,
            client,
            reaches,
            system,
            tools,
            messages,
            used: Usage::default(),
        };
        let first = json!({ "role": "user", "content": first });
        chat.messages.push(first);
        Ok(chat)
    }

    /// What the tools of the last turn answered.
    pub(super) fn tell(&mut self, done: Vec<Done>) {
        match self.account.provider {
            Provider::Anthropic => {
                let blocks = done.into_iter().map(|one| {
                    json!({ "type": "tool_result", "tool_use_id": one.id,
                        "content": one.text, "is_error": one.is_error })
                });
                let blocks: Vec<Value> = blocks.collect();
                self.messages
                    .push(json!({ "role": "user", "content": blocks }));
            }
            Provider::OpenAi => {
                self.messages.extend(done.into_iter().map(
                    |one| json!({ "role": "tool", "tool_call_id": one.id, "content": one.text }),
                ));
            }
        }
    }

    pub(super) async fn next(&mut self) -> Result<Turn, BlokError> {
        let answer = self.send().await?;
        let count = |names: &[&str]| -> u64 {
            let usage = &answer["usage"];
            names.iter().filter_map(|name| usage[*name].as_u64()).sum()
        };
        match self.account.provider {
            Provider::Anthropic => {
                self.used.input += count(&[
                    "input_tokens",
                    "cache_creation_input_tokens",
                    "cache_read_input_tokens",
                ]);
                self.used.output += count(&["output_tokens"]);
                ended(answer["stop_reason"].as_str())?;
                // Whole, its thinking too: the API refuses a history that changed.
                let content = answer["content"].clone();
                let turn = of_blocks(&content);
                self.messages
                    .push(json!({ "role": "assistant", "content": content }));
                Ok(turn)
            }
            Provider::OpenAi => {
                self.used.input += count(&["prompt_tokens"]);
                self.used.output += count(&["completion_tokens"]);
                let choice = &answer["choices"][0];
                ended(choice["finish_reason"].as_str())?;
                let turn = of_message(&choice["message"])?;
                self.messages.push(choice["message"].clone());
                Ok(turn)
            }
        }
    }

    async fn send(&self) -> Result<Value, BlokError> {
        let base = self.account.base();
        let key = &self.account.api_key;
        let model = &self.account.model;
        let request = match self.account.provider {
            Provider::Anthropic => {
                let body = json!({
                    "model": model, "max_tokens": MAX_TOKENS, "system": self.system,
                    "tools": self.tools, "messages": self.messages,
                    "cache_control": { "type": "ephemeral" },
                });
                let to = self.client.post(format!("{base}/v1/messages"));
                to.header("x-api-key", key)
                    .header("anthropic-version", CLAUDE_API)
                    .json(&body)
            }
            Provider::OpenAi => {
                let mut body =
                    json!({ "model": model, "tools": self.tools, "messages": self.messages });
                // Its own API gave the field a new name; the others know the first one.
                let limit = match self.account.api_base {
                    None => "max_completion_tokens",
                    Some(_) => "max_tokens",
                };
                body[limit] = json!(MAX_TOKENS);
                let to = self.client.post(format!("{base}/chat/completions"));
                let to = if key.is_empty() {
                    to
                } else {
                    to.bearer_auth(key)
                };
                to.json(&body)
            }
        };
        let request = request.build().map_err(|e| away(&e))?;
        if let Some(guard) = &self.reaches
            && guard.refuses(request.url()).await.is_some()
        {
            return Err(failed("ai_unavailable", UNREACHED));
        }
        let answer = self.client.execute(request).await;
        let answer = answer.map_err(|e| away(&e))?;
        let status = answer.status().as_u16();
        let body = read(answer).await?;
        let text = String::from_utf8_lossy(&body);
        if once_read(&text) > MAX_READ {
            return Err(failed("ai_unavailable", TOO_LONG));
        }
        if status == 200 {
            return serde_json::from_slice(&body).map_err(|_| {
                failed(
                    "ai_unavailable",
                    "The address did not answer as this API does.",
                )
            });
        }
        Err(self.trouble(status, &body))
    }

    /// Why the provider refused, in its own words and without the key.
    fn trouble(&self, status: u16, body: &[u8]) -> BlokError {
        let said: Value = serde_json::from_slice(body).unwrap_or_default();
        let said = said["error"]["message"].as_str().unwrap_or_default();
        let key = &self.account.api_key;
        let said = if key.is_empty() {
            said.to_owned()
        } else {
            said.replace(key.as_str(), "[key]")
        };
        let said: String = said.chars().take(300).collect();
        let said = if said.is_empty() {
            format!("The provider answered {status}.")
        } else {
            said
        };
        match status {
            401 | 403 => failed("ai_key_refused", &said),
            404 => failed("ai_model_unknown", &said),
            402 | 429 => failed("ai_limit", &said),
            400..=499 => failed("ai_refused", &said),
            _ => failed("ai_unavailable", &said),
        }
    }
}

fn failed(code: &str, why: &str) -> BlokError {
    let category = match code {
        "ai_unavailable" => ErrorCategory::Dependency,
        _ => ErrorCategory::Validation,
    };
    BlokError::new(code, why, NODE, category)
}

/// Without the address, which a person may not want on a shared screen.
fn away(e: &reqwest::Error) -> BlokError {
    let why = if e.is_timeout() {
        "The model took too long to answer."
    } else {
        UNREACHED
    };
    failed("ai_unavailable", why)
}

async fn read(mut answer: reqwest::Response) -> Result<Vec<u8>, BlokError> {
    let mut body = Vec::new();
    while let Some(piece) = answer.chunk().await.map_err(|e| away(&e))? {
        if body.len() + piece.len() > MAX_BODY {
            return Err(failed("ai_unavailable", TOO_LONG));
        }
        body.extend_from_slice(&piece);
    }
    Ok(body)
}

/// An answer cut short is not one to use.
fn ended(why: Option<&str>) -> Result<(), BlokError> {
    match why {
        Some("refusal" | "content_filter") => Err(refused(
            "ai_declined",
            "The model declined to answer this. Ask in other words.",
        )),
        Some("max_tokens" | "length" | "model_context_window_exceeded") => Err(refused(
            "ai_too_long",
            "The model's answer did not fit. Ask for less at a time.",
        )),
        _ => Ok(()),
    }
}

fn of_blocks(content: &Value) -> Turn {
    let mut turn = Turn::default();
    let text = |block: &Value, key: &str| block[key].as_str().unwrap_or_default().to_owned();
    for block in content.as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => turn.said.push_str(&text(block, "text")),
            Some("tool_use") => turn.calls.push(Call {
                id: text(block, "id"),
                name: text(block, "name"),
                input: Ok(block["input"].clone()),
            }),
            _ => {}
        }
    }
    turn
}

fn of_message(message: &Value) -> Result<Turn, BlokError> {
    if message["refusal"].as_str().is_some_and(|r| !r.is_empty()) {
        ended(Some("refusal"))?;
    }
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    let calls = message["tool_calls"].as_array().into_iter().flatten();
    let calls = calls.map(|call| {
        let asked = &call["function"];
        let written = text(&asked["arguments"]);
        Call {
            id: text(&call["id"]),
            name: text(&asked["name"]),
            input: serde_json::from_str(&written).map_err(|e| e.to_string()),
        }
    });
    Ok(Turn {
        said: text(&message["content"]),
        calls: calls.collect(),
    })
}
