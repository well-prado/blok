//! Bringing something into the project from Studio (BLOK-446): the terminal's own command runs in a
//! copy of the project, so Studio can add nothing the terminal would refuse. What it changed there
//! is the plan; a person sees it, and only then are the files written in the project. The files as
//! they were stay beside it, so an applied plan can be undone.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use blok_server::studio_api::plans::{Ask, ProjectPlans, Text};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::commands::migrate::checksum;
use crate::draft::{Change, Draft, policy};
use crate::mcp::child;
use crate::project::cli_io;

const NODE: &str = "studio.plans";
const FOLDER: &str = ".blok/studio/plans";
const PLAN: &str = "plan.json";
/// A command that clones the catalog on a slow network, or checks a large project.
const LIMIT: Duration = Duration::from_mins(3);
/// Plans kept; the oldest go first.
const KEEP: usize = 20;

pub(crate) struct Plans {
    root: PathBuf,
    /// One at a time: each reads the project, then writes.
    one: Mutex<()>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum State {
    Waiting,
    Applied,
    Undone,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Plan {
    id: String,
    state: State,
    at_ms: i64,
    /// What was asked, without the texts it wrote.
    ask: Value,
    /// What the command said.
    said: String,
    /// What `blokctl check` says of the project with the plan in it.
    check: Value,
}

fn refuse(code: &str, category: ErrorCategory, why: impl Into<String>) -> BlokError {
    BlokError::new(code, why.into(), NODE, category)
}

/// The arguments of the terminal's command for `ask`; `None`: it writes files itself.
fn command(ask: &Ask) -> Option<Vec<String>> {
    let mut args: Vec<&str> = Vec::new();
    let mut rule = None;
    match ask {
        Ask::NewNode { node, runtime } => args.extend(["new", "node", node, "--runtime", runtime]),
        Ask::AddNode { node } => args.extend(["node", "add", node]),
        Ask::AddConnector { name } => args.extend(["add", "connector", name]),
        Ask::AddRecipe { name, access } => {
            args.extend(["add", "recipe", name]);
            rule = access.as_deref();
        }
        Ask::AddBlock {
            name,
            adapter,
            access,
            ..
        } => {
            let adapter = adapter.as_deref().unwrap_or("sql");
            args.extend(["add", "block", name, "--db", adapter]);
            rule = access.as_deref();
        }
        Ask::Write { .. } => return None,
    }
    let with = match ask {
        Ask::AddBlock { with, .. } if !with.is_empty() => Some(with.join(",")),
        _ => None,
    };
    args.extend(with.iter().flat_map(|with| ["--with", with.as_str()]));
    args.extend(rule.iter().flat_map(|rule| ["--access", *rule]));
    Some(args.into_iter().map(str::to_owned).collect())
}

/// Whether each name in `ask` is a name, and not an option of the command.
fn plain(ask: &Ask) -> Result<(), BlokError> {
    let names: Vec<&str> = match ask {
        Ask::NewNode { node, runtime } => vec![node, runtime],
        Ask::AddNode { node } => vec![node],
        Ask::AddConnector { name } => vec![name],
        Ask::AddRecipe { name, access } => [name]
            .into_iter()
            .chain(access)
            .map(String::as_str)
            .collect(),
        Ask::AddBlock {
            name,
            adapter,
            with,
            access,
        } => {
            let more = adapter.iter().chain(with).chain(access);
            [name].into_iter().chain(more).map(String::as_str).collect()
        }
        Ask::Write { .. } => Vec::new(),
    };
    let fits = |name: &&str| {
        let start = name.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '@');
        start
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_/@.".contains(c))
    };
    match names.iter().find(|name| !fits(name)) {
        None => Ok(()),
        Some(odd) => Err(BlokError::invalid_input(
            format!("\"{odd}\" is not a name."),
            NODE,
        )),
    }
}

/// The error of a `blokctl` that ended with `error [code]: message`.
fn error_of(said: &child::Said) -> BlokError {
    let text = said.err.trim();
    let read = text.lines().find_map(|line| {
        let (code, message) = line.strip_prefix("error [")?.split_once("]: ")?;
        Some((code, message))
    });
    let (code, message) = read.unwrap_or(("not_done", text));
    let category = match code {
        code if code.ends_with("_not_found") => ErrorCategory::NotFound,
        code if code.contains("already") => ErrorCategory::Conflict,
        _ => ErrorCategory::Validation,
    };
    let more = json!({ "said": said.all() });
    refuse(code, category, message).with_details(more)
}

async fn blokctl(dir: &Path, args: &[String]) -> Result<child::Said, BlokError> {
    let exe = std::env::current_exe().map_err(|e| cli_io("find blokctl", &e))?;
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    child::blokctl(&exe, dir, &args, "", LIMIT).await
}

/// Writes the files a person wrote, each from the one they saw.
fn write(draft: &Draft, files: &BTreeMap<String, Option<Text>>) -> Result<(), BlokError> {
    for (path, written) in files {
        let path = policy::clean(path).map_err(|why| BlokError::invalid_input(why, NODE))?;
        let known = draft.known(&path);
        let rules = path == "alerts/rules.json";
        if !rules {
            // The code of a node too: this is the person at the machine, not an agent.
            policy::writable(&path, known, true)
                .map_err(|why| refuse("not_writable", ErrorCategory::Validation, why))?;
        }
        let now = known
            .then(|| std::fs::read(draft.app().join(&path)))
            .transpose()
            .map_err(|e| cli_io("read the file", &e))?;
        let hash = now.map(|bytes| checksum(&String::from_utf8_lossy(&bytes)));
        let Some(written) = written else {
            if !known {
                let why = format!("There is no {path}.");
                return Err(refuse("not_found", ErrorCategory::NotFound, why));
            }
            std::fs::remove_file(draft.app().join(&path))
                .map_err(|e| cli_io("delete the file", &e))?;
            continue;
        };
        if hash != written.base {
            let why = format!(
                "{path} changed since you opened it. Open it again, and write on what is there now."
            );
            let error = refuse("changed", ErrorCategory::Conflict, why);
            return Err(error.with_details(json!({ "file": path, "hash": hash })));
        }
        if written.text.len() > policy::MAX_FILE {
            let why = format!("{path} is over 512 KiB.");
            return Err(refuse("file_too_large", ErrorCategory::Validation, why));
        }
        crate::inside::write(&draft.app(), &path, &written.text)?;
    }
    Ok(())
}

/// How many lines a change adds and takes away.
fn lines(change: &Change) -> Value {
    let diff = change.diff();
    // The first two name the file.
    let body = || diff.lines().skip(2);
    json!({
        "added": body().filter(|line| line.starts_with('+')).count(),
        "removed": body().filter(|line| line.starts_with('-')).count(),
    })
}

fn text_of(bytes: Option<&Vec<u8>>) -> Value {
    json!(bytes.and_then(|bytes| std::str::from_utf8(bytes).ok()))
}

impl Plans {
    pub(crate) fn new(project_dir: &Path) -> Self {
        Self {
            root: project_dir.to_path_buf(),
            one: Mutex::new(()),
        }
    }

    fn open(&self, id: &str) -> Result<(Draft, Plan), BlokError> {
        let missing = || {
            let why = format!("There is no plan \"{id}\".");
            refuse("plan_not_found", ErrorCategory::NotFound, why)
        };
        // An odd id names no plan, and never a folder.
        let found = Draft::find_in(&self.root, FOLDER, id).map_err(|_| missing())?;
        let draft = found.ok_or_else(missing)?;
        let raw = std::fs::read_to_string(draft.dir().join(PLAN)).map_err(|_| missing())?;
        let plan = serde_json::from_str(&raw)
            .map_err(|e| refuse("broken_plan", ErrorCategory::Internal, e.to_string()))?;
        Ok((draft, plan))
    }

    fn save(draft: &Draft, plan: &Plan) -> Result<(), BlokError> {
        let text = serde_json::to_string_pretty(plan)
            .map_err(|e| BlokError::unexpected(e.to_string(), NODE))?;
        std::fs::write(draft.dir().join(PLAN), text).map_err(|e| cli_io("save the plan", &e))
    }

    /// Every plan that can be read, the newest first.
    fn all(&self) -> Vec<Plan> {
        let folder = std::fs::read_dir(self.root.join(FOLDER));
        let entries = folder.into_iter().flatten().flatten();
        let names = entries.map(|entry| entry.file_name().to_string_lossy().into_owned());
        let mut plans: Vec<Plan> = names
            .filter_map(|name| Some(self.open(&name).ok()?.1))
            .collect();
        plans.sort_by(|a, b| b.at_ms.cmp(&a.at_ms).then_with(|| b.id.cmp(&a.id)));
        plans
    }

    fn prune(&self) {
        for old in self.all().into_iter().skip(KEEP) {
            if let Ok((draft, _)) = self.open(&old.id) {
                // One left behind is taken by the next.
                let _ = draft.discard();
            }
        }
    }

    fn shown(draft: &Draft, plan: &Plan) -> Result<Value, BlokError> {
        let changes = draft.changes()?;
        let origins = draft.origins()?;
        let files: Vec<Value> = changes
            .iter()
            .map(|change| {
                let hash = change.after.as_deref().map(blok_registry::compute_digest);
                let from = origins
                    .get(&change.path)
                    .filter(|(_, own)| hash.is_some_and(|hash| hash.to_string() == *own));
                json!({
                    "file": change.path, "change": change.what(), "lines": lines(change),
                    // Ready-made, as it was published.
                    "from": from.map(|(name, _)| name),
                })
            })
            .collect();
        let mut out = json!(plan);
        out["files"] = json!(files);
        let packages = changes.iter().any(|change| change.path == "package.json");
        out["installPackages"] = json!(packages);
        Ok(out)
    }

    async fn run(&self, draft: &Draft, ask: Ask) -> Result<(Value, String), BlokError> {
        let mut kept = json!(ask);
        let Some(args) = command(&ask) else {
            if let Ask::Write { files } = &ask {
                write(draft, files)?;
                kept["files"] = json!(files.keys().collect::<Vec<_>>());
            }
            return Ok((kept, String::new()));
        };
        let said = blokctl(&draft.app(), &args).await?;
        if !said.ok {
            return Err(error_of(&said));
        }
        // It names files by where the copy is.
        let here = format!("{}/", draft.app().display());
        Ok((kept, said.all().replace(&here, "")))
    }

    async fn check(draft: &Draft) -> Result<Value, BlokError> {
        let args = ["check".to_owned(), "--json".to_owned()];
        let said = blokctl(&draft.app(), &args).await?;
        let report = serde_json::from_str(&said.out);
        Ok(report.unwrap_or_else(|_| json!({ "ok": said.ok, "said": said.all() })))
    }

    /// Changes the project with a plan in `from`, and leaves the plan in `to`.
    async fn turn(
        &self,
        id: &str,
        (from, to): (State, State),
        write: impl FnOnce(&Draft) -> Result<Result<Vec<Change>, Vec<String>>, BlokError>,
    ) -> Result<Value, BlokError> {
        let _one = self.one.lock().await;
        let (draft, mut plan) = self.open(id)?;
        if plan.state != from {
            let why = format!(
                "This plan is {}.",
                json!(plan.state).as_str().unwrap_or_default()
            );
            return Err(refuse("plan_state", ErrorCategory::Conflict, why));
        }
        let changes = write(&draft)?.map_err(|files| {
            let why = format!(
                "Nothing was written: {} changed in the project since.",
                files.join(", ")
            );
            let error = refuse("changed", ErrorCategory::Conflict, why);
            error.with_details(json!({ "files": files }))
        })?;
        plan.state = to;
        Self::save(&draft, &plan)?;
        let mut out = Self::shown(&draft, &plan)?;
        // The dev database ran them when the project loaded with them.
        let migrations = changes
            .iter()
            .filter(|c| to == State::Undone && c.before.is_none())
            .filter(|c| c.path.starts_with("migrations/"))
            .map(|c| c.path.as_str());
        let migrations: Vec<&str> = migrations.collect();
        out["resetDatabase"] = json!(!migrations.is_empty());
        Ok(out)
    }
}

#[async_trait]
impl ProjectPlans for Plans {
    async fn make(&self, ask: Ask) -> Result<Value, BlokError> {
        plain(&ask)?;
        let _one = self.one.lock().await;
        let now = chrono::Utc::now().timestamp_millis();
        let id = format!("p{now}");
        let draft = Draft::start_in(&self.root, FOLDER, &id)?;
        let made = async {
            let (ask, said) = self.run(&draft, ask).await?;
            if draft.changes()?.is_empty() {
                let why = "The project has all of it already.";
                return Err(refuse("nothing_to_change", ErrorCategory::Conflict, why));
            }
            let plan = Plan {
                id,
                state: State::Waiting,
                at_ms: now,
                ask,
                said,
                check: Self::check(&draft).await?,
            };
            draft.shrink()?;
            Self::save(&draft, &plan)?;
            Self::shown(&draft, &plan)
        };
        let made = made.await;
        if made.is_err() {
            draft.discard()?;
        }
        self.prune();
        made
    }

    async fn list(&self) -> Result<Value, BlokError> {
        let row = |plan: Plan| json!({ "id": plan.id, "state": plan.state, "atMs": plan.at_ms, "ask": plan.ask });
        let plans: Vec<Value> = self.all().into_iter().map(row).collect();
        Ok(json!({ "plans": plans }))
    }

    async fn read(&self, id: String) -> Result<Value, BlokError> {
        let (draft, plan) = self.open(&id)?;
        Self::shown(&draft, &plan)
    }

    async fn file(&self, id: String, file: String) -> Result<Value, BlokError> {
        let (draft, _) = self.open(&id)?;
        let changes = draft.changes()?;
        let change = changes.iter().find(|change| change.path == file);
        let change = change.ok_or_else(|| {
            let why = format!("This plan leaves {file} as it is.");
            refuse("not_found", ErrorCategory::NotFound, why)
        })?;
        Ok(json!({
            "file": file, "change": change.what(), "diff": change.diff(),
            "before": text_of(change.before.as_ref()), "after": text_of(change.after.as_ref()),
        }))
    }

    async fn apply(&self, id: String) -> Result<Value, BlokError> {
        let write = |draft: &Draft| {
            let conflicts = draft.conflicts(&draft.changes()?)?;
            if conflicts.is_empty() {
                draft.apply().map(Ok)
            } else {
                Ok(Err(conflicts))
            }
        };
        self.turn(&id, (State::Waiting, State::Applied), write)
            .await
    }

    async fn undo(&self, id: String) -> Result<Value, BlokError> {
        self.turn(&id, (State::Applied, State::Undone), Draft::undo)
            .await
    }

    async fn discard(&self, id: String) -> Result<Value, BlokError> {
        let _one = self.one.lock().await;
        self.open(&id)?.0.discard()?;
        Ok(json!({ "id": id, "discarded": true }))
    }

    async fn source(&self, file: String) -> Result<Value, BlokError> {
        let missing = || {
            let why = format!("The project has no {file}.");
            refuse("not_found", ErrorCategory::NotFound, why)
        };
        let path = policy::clean(&file).map_err(|why| BlokError::invalid_input(why, NODE))?;
        if policy::hidden(&path) {
            return Err(missing());
        }
        let found = crate::inside::guard(&self.root, &path)?;
        let size = found.metadata().map_err(|_| missing())?;
        if !size.is_file() {
            return Err(missing());
        }
        if size.len() > policy::MAX_FILE as u64 {
            let why = format!("{path} is over 512 KiB.");
            return Err(refuse("file_too_large", ErrorCategory::Validation, why));
        }
        let text = std::fs::read_to_string(&found).map_err(|_| {
            let why = format!("{path} is not a text file.");
            refuse("not_text", ErrorCategory::Validation, why)
        })?;
        Ok(json!({ "file": path, "hash": checksum(&text), "text": text }))
    }
}
