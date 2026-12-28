//! A workflow asked for in words (BLOK-451): the person's own model writes it, on the nodes there
//! are, and `blokctl check` has the last word. The model sees names and contracts. The values of a
//! workflow stay here (`mask.rs`), and so do runs, connections and secrets, which nothing in this
//! folder reads. Under `blokctl dev` the project is a folder and the account a file of the person's;
//! in the Studio of a published app the project is its last release and its repository, and the
//! account is in the person's browser (BLOK-697).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, NodeContract, Shape};
use blok_engine::releases::once_read;
use blok_server::OutboundGuard;
use blok_server::studio_api::ask::{Account, Ask, Assistant, Browser, Known, Person};
use blok_server::studio_api::files::ProjectFiles;
use serde_json::{Map, Value, json};

mod account;
mod mask;
mod model;
mod seal;

use crate::commands::query_types::query_rows;
use crate::mcp::tools::{Kind, Tools};
use crate::project::{cli_io, home_dir, load_queries, load_templates};
use account::{Accounts, Kept, bad, made_of};
use mask::Mask;
use model::{Call, Chat, Done};
use seal::Seal;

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

/// Asks at once in the Studio of published apps. Each takes about 12 MB at most (its conversation,
/// the request made of it, the workflow twice and a proposal), and together they fit in the quarter
/// of the memory that the Studio of many projects leaves alone.
const AT_ONCE: usize = 8;
/// Of them, those of one project, so that no project keeps the others waiting.
const OF_A_PROJECT: usize = 3;
/// The most a workflow may take once read: past it no model writes it whole either.
const READ_MOST: usize = 2 << 20;
/// The tools of one answer that are run.
const MOST_CALLS: usize = 32;
/// Of the check's problems that are told, in bytes.
const MOST_SAID: usize = 16 << 10;

/// What the prompt says of finding nodes, and of one the project lacks.
const FINDS: [&str; 2] = [
    "; `search_catalog` finds others (Slack, Stripe, e-mail)",
    "If the best node is not in the project yet, call `bring` with its connector, or with the node alone, and stop: the person decides.",
];
/// The same where the app is published, and nothing can be brought into it.
const FINDS_NOTHING: [&str; 2] = [
    ", and there are no others here",
    "If the project lacks the node for it, do not work around that: call no tool, and say in one sentence what is missing and that it is brought with `blokctl dev`, where the project is.",
];

const LACKS: &str = "The project does not have it, and nothing can be brought in here.";

/// The people who are asking now: each asks one thing at a time, so a second window does not spend
/// twice.
#[derive(Default)]
struct Turns(Mutex<BTreeMap<String, String>>);

struct Turn<'a> {
    of: &'a Turns,
    who: String,
}

impl Turns {
    /// The turn of `who`, who asks in `project`, when there are limits to share with others.
    fn take(&self, who: String, project: Option<&str>) -> Result<Turn<'_>, BlokError> {
        let wait = |code, why| BlokError::new(code, why, NODE, ErrorCategory::Conflict);
        let mut asking = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if asking.contains_key(&who) {
            let why = "Another window is asking. Wait for its answer.";
            return Err(wait("already_asking", why));
        }
        if let Some(project) = project {
            let here = asking.values().filter(|of| *of == project).count();
            if asking.len() >= AT_ONCE || here >= OF_A_PROJECT {
                let why = "Many people are asking now. Try again in a minute.";
                return Err(wait("studio_busy", why));
            }
        }
        asking.insert(who.clone(), project.unwrap_or_default().to_owned());
        Ok(Turn { of: self, who })
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut asking = self.of.0.lock().unwrap_or_else(PoisonError::into_inner);
        asking.remove(&self.who);
    }
}

/// What the Studio of published apps asks with, once for all of its projects.
pub(crate) struct Served {
    seal: Seal,
    /// `None` when the operator lets it reach the network it is in.
    reaches: Option<OutboundGuard>,
    turns: Turns,
}

impl Served {
    /// `secret` seals the accounts; without one they last as long as this process. `opened`: whether
    /// a model of the server's own network may be asked (`BLOK_HTTP_ALLOW_PRIVATE`).
    pub(crate) fn new(secret: Option<&[u8]>, opened: bool) -> Result<Self, BlokError> {
        Ok(Self {
            seal: Seal::new(secret)?,
            reaches: (!opened).then(OutboundGuard::default),
            turns: Turns::default(),
        })
    }

    fn account(&self, person: &Person) -> Option<Kept> {
        let (who, kept) = (person.id.as_ref()?, person.kept.as_ref()?);
        self.seal.open(kept, who, now())
    }

    /// Refuses an address of this server's network where it is typed; what a name leads to is
    /// looked at on each request.
    fn takes(&self, account: &Kept) -> Result<(), BlokError> {
        let Some(guard) = &self.reaches else {
            return Ok(());
        };
        let url = reqwest::Url::parse(account.base()).ok();
        let is_public = url.is_some_and(|url| {
            let is_here = url.host_str() == Some("localhost");
            url.scheme() == "https" && !is_here && guard.refuse_url(&url).is_none()
        });
        if is_public {
            return Ok(());
        }
        let why = "The address starts with https:// and is on the internet: this Studio is on a server, which does not reach your computer.";
        Err(bad(why))
    }
}

fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.unwrap_or_default().as_secs()
}

/// Where the project is, and who keeps the account.
enum Place {
    Here {
        dir: PathBuf,
        accounts: Accounts,
        tools: Box<Tools>,
        turns: Turns,
    },
    Published {
        served: Arc<Served>,
        project: String,
        files: Arc<dyn ProjectFiles>,
    },
}

pub(crate) struct OwnModel(Place);

impl OwnModel {
    pub(crate) fn new(dir: &Path) -> Result<Self, BlokError> {
        Ok(Self(Place::Here {
            dir: dir
                .canonicalize()
                .map_err(|e| cli_io("open the project", &e))?,
            accounts: Accounts::new(home_dir()),
            // It has no tool that reads the app, so there is no address to give.
            tools: Box::new(Tools::new(dir, "", false)?),
            turns: Turns::default(),
        }))
    }

    /// For the published app `project`, whose repository's queries are in `files`.
    pub(crate) fn published(
        served: Arc<Served>,
        project: &str,
        files: Arc<dyn ProjectFiles>,
    ) -> Self {
        Self(Place::Published {
            served,
            project: project.to_owned(),
            files,
        })
    }

    /// `account` as the page gets it: it says where the key is, or will be.
    fn told(&self, mut account: Value) -> Value {
        account["keptIn"] = json!(match self.0 {
            Place::Here { .. } => "computer",
            Place::Published { .. } => "browser",
        });
        account
    }

    fn account_of(&self, person: &Person) -> Option<Kept> {
        match &self.0 {
            Place::Here { accounts, .. } => accounts.read(),
            Place::Published { served, .. } => served.account(person),
        }
    }

    /// The person's turn; nobody signs in to `blokctl dev`, so there everybody is one.
    fn turn(&self, person: &Person) -> Result<Turn<'_>, BlokError> {
        let who = person.id.clone().unwrap_or_default();
        match &self.0 {
            Place::Here { turns, .. } => turns.take(who, None),
            Place::Published {
                served, project, ..
            } => served.turns.take(who, Some(project)),
        }
    }

    fn prompt(&self) -> String {
        let [others, missing] = match self.0 {
            Place::Here { .. } => FINDS,
            Place::Published { .. } => FINDS_NOTHING,
        };
        let prompt = PROMPT.replace("{{others}}", others);
        prompt.replace("{{missing}}", missing)
    }

    fn tools(&self) -> Vec<Value> {
        let mut tools: Vec<Value> = serde_json::from_str(TOOLS).unwrap_or_default();
        if matches!(self.0, Place::Published { .. }) {
            tools.retain(|tool| tool["name"] != "search_catalog" && tool["name"] != "bring");
        }
        tools
    }

    /// Where a model's address may lead.
    fn reaches(&self) -> Option<OutboundGuard> {
        match &self.0 {
            Place::Here { .. } => None,
            Place::Published { served, .. } => served.reaches.clone(),
        }
    }

    /// The queries and the templates of the project. A published app's templates are not read.
    async fn texts(&self) -> Result<Texts, BlokError> {
        let files = match &self.0 {
            Place::Here { dir, .. } => {
                return Ok(Texts {
                    queries: load_queries(dir).unwrap_or_default(),
                    templates: load_templates(dir)
                        .unwrap_or_default()
                        .into_keys()
                        .collect(),
                    rows: query_rows(dir),
                });
            }
            Place::Published { files, .. } => Arc::clone(files),
        };
        let read = tokio::task::spawn_blocking(move || files.queries()).await;
        let read = read.map_err(|e| BlokError::unexpected(e.to_string(), NODE))??;
        let queries = read.unwrap_or_default().into_iter();
        Ok(Texts {
            queries: queries.map(|(name, one)| (name, one.text)).collect(),
            ..Texts::default()
        })
    }
}

#[derive(Default)]
struct Texts {
    queries: BTreeMap<String, String>,
    templates: Vec<String>,
    rows: Vec<(String, Shape)>,
}

#[async_trait]
impl Assistant for OwnModel {
    fn account(&self, person: &Person) -> Value {
        self.told(match &self.0 {
            Place::Here { accounts, .. } => accounts.show(),
            Place::Published { served, .. } => match served.account(person) {
                Some(kept) => kept.shown(),
                None => json!({ "set": false }),
            },
        })
    }

    fn keep(&self, person: &Person, account: &Account) -> Result<(Value, Browser), BlokError> {
        let served = match &self.0 {
            Place::Here { accounts, .. } => {
                return Ok((self.told(accounts.keep(account)?), Browser::Same));
            }
            Place::Published { served, .. } => served,
        };
        let Some(who) = &person.id else {
            let why = "This Studio does not know who you are. Sign in with a key of it.";
            return Err(refused("no_person", why));
        };
        let made = made_of(account, served.account(person))?;
        served.takes(&made)?;
        let (sealed, seconds) = served.seal.close(&made, who, now())?;
        let shown = self.told(made.shown());
        Ok((shown, Browser::Keep { sealed, seconds }))
    }

    fn forget(&self) -> Result<(Value, Browser), BlokError> {
        Ok(match &self.0 {
            Place::Here { accounts, .. } => (self.told(accounts.forget()?), Browser::Same),
            Place::Published { .. } => (self.told(json!({ "set": false })), Browser::Forget),
        })
    }

    async fn write(&self, person: Person, ask: Ask, known: Known) -> Result<Value, BlokError> {
        let Some(account) = self.account_of(&person) else {
            let why = "There is no AI key. Save yours in the settings first.";
            return Err(refused("no_ai_key", why));
        };
        let words = ask.words.trim();
        if words.is_empty() || words.chars().count() > LONGEST_WORDS {
            let why = format!("Say what you want in up to {LONGEST_WORDS} characters.");
            return Err(refused("invalid_words", why));
        }
        if once_read(&ask.text) > READ_MOST {
            let why = "This workflow is too large to ask about. Edit it in your editor.";
            return Err(refused("ai_too_long", why));
        }
        let _turn = self.turn(&person)?;
        let desk = Desk::new(self, &ask, &known, &self.texts().await?)?;
        let first = desk.brief(words);
        let mut chat = Chat::new(
            &account,
            self.reaches(),
            self.prompt(),
            &self.tools(),
            &first,
        )?;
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
    fn new(
        of: &'a OwnModel,
        ask: &Ask,
        known: &'a Known,
        texts: &Texts,
    ) -> Result<Self, BlokError> {
        let Ok(Value::Object(now)) = serde_json::from_str(&ask.text) else {
            let why = "The workflow is not a JSON object.";
            return Err(refused("invalid_workflow", why));
        };
        let Texts {
            queries, templates, ..
        } = texts;
        let mut names: BTreeSet<&str> = known.nodes.iter().map(|node| node.id.as_str()).collect();
        names.extend(known.workflows.iter().map(|workflow| workflow.id.as_str()));
        names.extend(known.connections.iter().map(String::as_str));
        names.extend(queries.keys().chain(templates).map(String::as_str));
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
            "queries": queries_of(texts),
            "templates": templates,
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
        let mut had = BTreeSet::new();
        for _ in 0..MOST_TURNS {
            let turn = chat.next().await?;
            said = turn.said;
            if turn.calls.is_empty() {
                break;
            }
            if turn.calls.len() > MOST_CALLS {
                let why = "The model asked for too many things at once. Ask in other words.";
                return Err(refused("ai_too_long", why));
            }
            let mut done = Vec::new();
            for call in turn.calls {
                let id = call.id.clone();
                let (text, is_error) = match self.once(call, &mut had, &mut last).await {
                    Did::Told(text) => (text, false),
                    Did::Wrong(text) => (text, true),
                    Did::Over(answer) => return Ok(answer),
                };
                let one = Done { id, text, is_error };
                chat.makes_room_for(&one)?;
                done.push(one);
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

    /// What was read stays in the conversation, so it is told once.
    async fn once(&self, call: Call, had: &mut BTreeSet<String>, last: &mut Option<Value>) -> Did {
        let asked = match &call.input {
            Ok(input) if call.name != "propose" => format!("{} {input}", call.name),
            _ => return self.answer(call, last).await,
        };
        if had.contains(&asked) {
            return Did::Wrong("You have the answer to this above.".to_owned());
        }
        let did = self.answer(call, last).await;
        if matches!(did, Did::Told(_)) {
            had.insert(asked);
        }
        did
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
            "guide" => match crate::mcp::guide::read(input["topic"].as_str()) {
                Ok(text) => Did::Told(text),
                Err(err) => Did::Wrong(err.message),
            },
            name @ "search_catalog" => self.tool(name, input).await,
            _ => Did::Wrong("There is no tool with this name.".to_owned()),
        }
    }

    async fn tool(&self, name: &str, input: Value) -> Did {
        let Place::Here { tools, .. } = &self.of.0 else {
            return Did::Wrong(LACKS.to_owned());
        };
        match tools.call(name, input).await {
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
        let Place::Here { tools, .. } = &self.of.0 else {
            return Did::Wrong(LACKS.to_owned());
        };
        match tools.offers(of, name).await {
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
        self.mask.restore(&mut made, READ_MOST)?;
        if once_read(&made.to_string()) > READ_MOST {
            return Err("The workflow is too large. Make it smaller.".to_owned());
        }
        let checked = (self.known.check)(format!("{made:#}\n")).await;
        let checked = checked.ok_or("The check stopped halfway. Propose again.")?;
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
        // Whole lines: half of a value would not be found, to be hidden.
        let mut room = MOST_SAID;
        let lines = lines.map_while(|line| {
            room = room.checked_sub(line.len())?;
            Some(line)
        });
        let lines: Vec<String> = lines.collect();
        self.hide(&format!("It did not pass:\n{}", lines.join("\n")))
    }

    fn hide(&self, message: &str) -> String {
        let Place::Here { dir, .. } = &self.of.0 else {
            return self.mask.hide(message);
        };
        self.mask
            .hide(&message.replace(dir.to_string_lossy().as_ref(), "."))
    }
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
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
fn queries_of(texts: &Texts) -> Vec<Value> {
    let (parsed, _) = blok_engine::queries::named_queries(&texts.queries);
    let told = parsed.iter().map(|(name, query)| {
        let columns = texts.rows.iter().find_map(|(of, row)| match row {
            Shape::Object(row) if of == name => {
                Some(row.fields.iter().map(|f| &f.name).collect::<Vec<_>>())
            }
            _ => None,
        });
        json!({ "name": name, "params": query.params, "columns": columns })
    });
    told.collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn no_project_takes_every_place() {
        let turns = Turns::default();
        let take = |who: &str, project| turns.take(who.to_owned(), Some(project));
        let code = |turn: Result<Turn<'_>, BlokError>| turn.err().unwrap().code;
        let mut held: Vec<_> = ["a", "b", "c"].map(|who| take(who, "shop").unwrap()).into();
        assert_eq!(code(take("d", "shop")), "studio_busy");
        assert_eq!(code(take("a", "bank")), "already_asking");
        held.extend(["d", "e", "f"].map(|who| take(who, "bank").unwrap()));
        held.extend(["g", "h"].map(|who| take(who, "farm").unwrap()));
        assert_eq!(code(take("i", "farm")), "studio_busy");
        held.remove(0);
        assert!(take("i", "shop").is_ok());
    }
}
