//! A workflow asked for in words (BLOK-451): the person's own model writes it, on the nodes there
//! are, and `blokctl check` has the last word. The model sees names and contracts. The values of a
//! workflow stay here (`mask.rs`), and so do runs, connections and secrets, which nothing in this
//! folder reads.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, NodeContract, Shape};
use blok_server::studio_api::ask::{Account, Ask, Assistant, Check, Known};
use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

mod account;
mod mask;
mod model;

use crate::commands::query_types::query_rows;
use crate::mcp::tools::{Kind, Tools};
use crate::project::{cli_io, home_dir, load_queries, load_templates};
use account::Accounts;
use mask::Mask;
use model::{Call, Chat, Done};

const NODE: &str = "studio.ask";
const PROMPT: &str = include_str!("prompt.md");
const TOOLS: &str = include_str!("tools.json");
/// The most times the model answers for one ask, so a lost one stops spending.
const MOST_TURNS: usize = 16;
/// The most it may write for one ask, over all its answers.
const MOST_WRITTEN: u64 = 60_000;
const WHOLE_ASK: Duration = Duration::from_mins(6);
const LONGEST_WORDS: usize = 4_000;

fn refused(code: &str, why: impl Into<String>) -> BlokError {
    BlokError::new(code, why.into(), NODE, ErrorCategory::Validation)
}

pub(crate) struct OwnModel {
    dir: PathBuf,
    accounts: Accounts,
    tools: Tools,
    /// One ask at a time: a second window does not spend twice.
    turn: Mutex<()>,
}

impl OwnModel {
    pub(crate) fn new(dir: &Path) -> Result<Self, BlokError> {
        Ok(Self {
            dir: dir
                .canonicalize()
                .map_err(|e| cli_io("open the project", &e))?,
            accounts: Accounts::new(home_dir()),
            // It has no tool that reads the app, so there is no address to give.
            tools: Tools::new(dir, "", false)?,
            turn: Mutex::new(()),
        })
    }
}

#[async_trait]
impl Assistant for OwnModel {
    fn is_ready(&self) -> bool {
        self.accounts.read().is_some()
    }

    fn account(&self) -> Result<Value, BlokError> {
        Ok(self.accounts.show())
    }

    fn keep(&self, account: &Account) -> Result<Value, BlokError> {
        self.accounts.keep(account)
    }

    fn forget(&self) -> Result<Value, BlokError> {
        self.accounts.forget()
    }

    async fn write(&self, ask: Ask, known: Known) -> Result<Value, BlokError> {
        let Some(account) = self.accounts.read() else {
            let why = "There is no AI key. Save yours in the settings first.";
            return Err(refused("no_ai_key", why));
        };
        let words = ask.words.trim();
        if words.is_empty() || words.chars().count() > LONGEST_WORDS {
            let why = format!("Say what you want in up to {LONGEST_WORDS} characters.");
            return Err(refused("invalid_words", why));
        }
        let _turn = self.turn.try_lock().map_err(|_| {
            let why = "Another window is asking. Wait for its answer.";
            BlokError::new("already_asking", why, NODE, ErrorCategory::Conflict)
        })?;
        let desk = Desk::new(self, &ask, &known)?;
        let first = desk.brief(words);
        let tools: Vec<Value> = serde_json::from_str(TOOLS).unwrap_or_default();
        let mut chat = Chat::new(&account, PROMPT.to_owned(), &tools, &first)?;
        let answer = tokio::time::timeout(WHOLE_ASK, desk.converse(&mut chat)).await;
        let mut answer = answer.map_err(|_| {
            let why = "The model took too long. Ask for less at a time.";
            refused("ai_too_long", why)
        })??;
        answer["model"] = json!(account.model);
        answer["usage"] = json!(chat.used);
        Ok(answer)
    }
}

/// What one ask is answered from.
struct Desk<'a> {
    of: &'a OwnModel,
    known: &'a Known,
    /// The workflow as it is.
    now: Map<String, Value>,
    /// The same, as the model sees it.
    shown: Value,
    mask: Mask,
    project: Value,
}

/// What a tool did to the conversation.
enum Did {
    Told(String),
    /// The model may try again.
    Wrong(String),
    /// It is over, with this for the page.
    Over(Value),
}

/// A proposal that names only nodes there are.
struct Proposal {
    answer: Value,
    is_clean: bool,
}

impl<'a> Desk<'a> {
    fn new(of: &'a OwnModel, ask: &Ask, known: &'a Known) -> Result<Self, BlokError> {
        let Ok(Value::Object(now)) = serde_json::from_str(&ask.text) else {
            let why = "The workflow is not a JSON object.";
            return Err(refused("invalid_workflow", why));
        };
        let queries = load_queries(&of.dir).unwrap_or_default();
        let templates = load_templates(&of.dir).unwrap_or_default();
        let mut names: BTreeSet<&str> = known.nodes.iter().map(|node| node.id.as_str()).collect();
        names.extend(known.workflows.iter().map(|workflow| workflow.id.as_str()));
        names.extend(known.connections.iter().map(String::as_str));
        names.extend(queries.keys().chain(templates.keys()).map(String::as_str));
        let (mut shown, mask) =
            Mask::over(&Value::Object(now.clone()), &|text| names.contains(text));
        if let Some(fields) = shown.as_object_mut() {
            fields.remove("$schema");
        }
        let project = json!({
            "nodes": known.nodes.iter().map(in_a_line).collect::<Vec<_>>(),
            "workflows": known.workflows.iter()
                .map(|one| json!({ "id": one.id, "description": one.description, "input": one.input }))
                .collect::<Vec<_>>(),
            "queries": queries_of(&of.dir, &queries),
            "templates": templates.keys().collect::<Vec<_>>(),
            "connections": known.connections,
        });
        Ok(Self {
            of,
            known,
            now,
            shown,
            mask,
            project,
        })
    }

    fn brief(&self, words: &str) -> String {
        format!(
            "<project>\n{}\n</project>\n\n<workflow>\n{}\n</workflow>\n\n<asked>\n{words}\n</asked>",
            self.project, self.shown,
        )
    }

    async fn converse(&self, chat: &mut Chat<'_>) -> Result<Value, BlokError> {
        let mut last: Option<Value> = None;
        let mut said = String::new();
        for _ in 0..MOST_TURNS {
            let turn = chat.next().await?;
            said = turn.said;
            if turn.calls.is_empty() {
                break;
            }
            let mut done = Vec::new();
            for call in turn.calls {
                let id = call.id.clone();
                let (text, is_error) = match self.answer(call, &mut last).await {
                    Did::Told(text) => (text, false),
                    Did::Wrong(text) => (text, true),
                    Did::Over(answer) => return Ok(answer),
                };
                done.push(Done { id, text, is_error });
            }
            if chat.used.output > MOST_WRITTEN {
                break;
            }
            chat.tell(done);
        }
        // What the check still finds is shown on the blocks, as in any draft.
        last.ok_or_else(|| {
            let said: String = said.trim().chars().take(300).collect();
            let why = if said.is_empty() {
                "The model came to no workflow. Ask in other words.".to_owned()
            } else {
                said
            };
            refused("nothing_proposed", why)
        })
    }

    async fn answer(&self, call: Call, last: &mut Option<Value>) -> Did {
        let input = match call.input {
            Ok(input) => input,
            Err(why) => return Did::Wrong(format!("The arguments are not JSON: {why}")),
        };
        let text = |key: &str| input[key].as_str().unwrap_or_default().to_owned();
        match call.name.as_str() {
            "propose" => match self.propose(&input["workflow"]).await {
                Ok(made) if made.is_clean => Did::Over(made.answer),
                Ok(made) => {
                    let wrong = self.said_of(&made.answer["problems"]);
                    *last = Some(made.answer);
                    Did::Wrong(wrong)
                }
                Err(why) => Did::Wrong(why),
            },
            "bring" => self.bring(&text("kind"), &text("name")).await,
            "node_contract" => self.contract(&text("id")).await,
            name @ ("search_catalog" | "guide") => self.tool(name, input).await,
            other => Did::Wrong(format!("There is no tool \"{other}\".")),
        }
    }

    async fn tool(&self, name: &str, input: Value) -> Did {
        match self.of.tools.call(name, input).await {
            Ok(text) => Did::Told(text),
            Err(err) => Did::Wrong(self.hide(&err.message)),
        }
    }

    async fn contract(&self, id: &str) -> Did {
        if let Some(node) = self.known.nodes.iter().find(|node| node.id == id) {
            return Did::Told(whole(node).to_string());
        }
        if let Some(one) = self.known.workflows.iter().find(|one| one.id == id) {
            return Did::Told(json!({ "id": one.id, "input": one.input }).to_string());
        }
        self.tool("node_contract", json!({ "id": id })).await
    }

    async fn bring(&self, kind: &str, name: &str) -> Did {
        let of = match kind {
            "connector" => Kind::Connector,
            "node" => Kind::Node,
            _ => return Did::Wrong("The kind is connector or node.".to_owned()),
        };
        if self.known.nodes.iter().any(|node| node.id == name) {
            return Did::Wrong(format!("The project has {name} already."));
        }
        match self.of.tools.offers(of, name).await {
            Ok(true) => Did::Over(json!({ "needs": { "kind": kind, "name": name } })),
            Ok(false) => Did::Wrong(format!(
                "The catalog has no {kind} {name}. Find it with search_catalog."
            )),
            Err(err) => Did::Wrong(self.hide(&err.message)),
        }
    }

    async fn propose(&self, given: &Value) -> Result<Proposal, String> {
        // Some models write the object as a text.
        let written = given
            .as_str()
            .and_then(|text| serde_json::from_str(text).ok());
        let Value::Object(mut made) = written.unwrap_or_else(|| given.clone()) else {
            return Err("\"workflow\" is the whole workflow, a JSON object.".to_owned());
        };
        // Its address is the person's: the file has it, and other workflows call it.
        for field in ["$schema", "name", "version"] {
            match self.now.get(field) {
                Some(own) => made.insert(field.to_owned(), own.clone()),
                None => made.remove(field),
            };
        }
        made.entry("trigger").or_insert_with(|| json!({}));
        if !made.get("steps").is_some_and(Value::is_array) {
            return Err("\"steps\" is a list, with a step at least.".to_owned());
        }
        let mut made = Value::Object(made);
        let unknown = |mark: String| format!("There is no {mark}. Write the text itself.");
        self.mask.restore(&mut made).map_err(unknown)?;
        let checked = checked(&self.known.check, format!("{made:#}\n")).await?;
        let problems = &checked["problems"];
        let is_there = |code: &str| list(problems).iter().any(|one| one["code"] == code);
        if is_there("unknown-node") || is_there("unreadable-file") {
            return Err(self.said_of(problems));
        }
        Ok(Proposal {
            is_clean: checked["ok"] == true,
            answer: json!({ "definition": made, "problems": problems }),
        })
    }

    /// The check's problems for the model, with the person's values hidden again.
    fn said_of(&self, problems: &Value) -> String {
        let lines = list(problems).iter().map(|one| {
            let text = |key: &str| one[key].as_str().unwrap_or_default();
            let place = text("at");
            let hint = text("suggestion");
            format!("- {} {place}: {} {hint}", text("severity"), text("message"))
        });
        let lines: Vec<String> = lines.collect();
        self.hide(&format!("It did not pass:\n{}", lines.join("\n")))
    }

    fn hide(&self, message: &str) -> String {
        let here = self.of.dir.to_string_lossy();
        self.mask.hide(&message.replace(here.as_ref(), "."))
    }
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

/// Away from the requests: it reads the project's files.
async fn checked(check: &Check, text: String) -> Result<Value, String> {
    let check = Check::clone(check);
    let done = tokio::task::spawn_blocking(move || check(&text)).await;
    done.map_err(|_| "The check stopped halfway. Propose again.".to_owned())
}

/// A node in the list: its id, what it does and what it needs.
fn in_a_line(node: &NodeContract) -> Value {
    let about = node.description.split(". ").next().unwrap_or_default();
    json!([node.id, about])
}

/// What a step needs to know of a node.
fn whole(node: &NodeContract) -> Value {
    let whole = json!(node);
    let fields = [
        "id",
        "description",
        "input",
        "output",
        "errors",
        "errorInputs",
        "effects",
        "connections",
    ];
    let told = fields.iter().filter(|field| !whole[**field].is_null());
    let told = told.map(|field| ((*field).to_owned(), whole[*field].clone()));
    Value::Object(told.collect())
}

/// Each query's parameters and columns, never its text, where somebody may have written a value.
fn queries_of(dir: &Path, texts: &BTreeMap<String, String>) -> Vec<Value> {
    let rows = query_rows(dir);
    let (parsed, _) = blok_engine::queries::named_queries(texts);
    let told = parsed.iter().map(|(name, query)| {
        let columns = rows.iter().find_map(|(of, row)| match row {
            Shape::Object(row) if of == name => {
                Some(row.fields.iter().map(|f| &f.name).collect::<Vec<_>>())
            }
            _ => None,
        });
        json!({ "name": name, "params": query.params, "columns": columns })
    });
    told.collect()
}
