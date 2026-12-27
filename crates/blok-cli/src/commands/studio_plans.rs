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
use crate::commands::release_notes::CURRENT;
use crate::commands::self_update;
use crate::commands::{observability_files, studio_settings};
use crate::draft::{Change, Draft, policy};
use crate::mcp::child;
use crate::project::cli_io;

const NODE: &str = "studio.plans";
const FOLDER: &str = ".blok/studio/plans";
const PLAN: &str = "plan.json";
/// The `blokctl` of a newer release, in the plan's folder until it takes the place of this one.
const NEWER: &str = "blokctl.exe";
/// Where a release leaves its version of a file the project moved or deleted.
const PROPOSED: &str = ".blok/upgrade/";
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
    /// The newer BLOK it brings, whose `blokctl` waits in the plan's folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    release: Option<String>,
}

fn refuse(code: &str, category: ErrorCategory, why: impl Into<String>) -> BlokError {
    BlokError::new(code, why.into(), NODE, category)
}

/// The arguments of the terminal's command for `ask`; `None`: it writes files itself.
fn command(ask: &Ask) -> Option<Vec<String>> {
    let mut args: Vec<&str> = Vec::new();
    let mut rule = None;
    let mut oauth_client = None;
    match ask {
        Ask::NewNode { node, runtime } => args.extend(["new", "node", node, "--runtime", runtime]),
        Ask::AddNode { node } => args.extend(["node", "add", node]),
        Ask::AddConnector { name } => args.extend(["add", "connector", name]),
        Ask::AddAccount {
            name,
            connector,
            client,
        } => {
            args.extend(["connection", "connect", name, "--no-sign-in"]);
            args.extend(["--connector", connector]);
            oauth_client = client.as_deref();
        }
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
        Ask::Upgrade { .. } => args.extend(["upgrade", "--no-self"]),
        Ask::Write { .. } | Ask::Settings { .. } => return None,
    }
    let with = match ask {
        Ask::AddBlock { with, .. } if !with.is_empty() => Some(with.join(",")),
        _ => None,
    };
    args.extend(with.iter().flat_map(|with| ["--with", with.as_str()]));
    args.extend(rule.iter().flat_map(|rule| ["--access", *rule]));
    args.extend(oauth_client.iter().flat_map(|name| ["--client", *name]));
    Some(args.into_iter().map(str::to_owned).collect())
}

/// Whether each name in `ask` is a name, and not an option of the command.
fn plain(ask: &Ask) -> Result<(), BlokError> {
    let names: Vec<&str> = match ask {
        Ask::NewNode { node, runtime } => vec![node, runtime],
        Ask::AddNode { node } => vec![node],
        Ask::AddConnector { name } => vec![name],
        Ask::AddAccount {
            name,
            connector,
            client,
        } => [name, connector]
            .into_iter()
            .chain(client)
            .map(String::as_str)
            .collect(),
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
        Ask::Upgrade { to } => to.iter().map(String::as_str).collect(),
        Ask::Write { .. } | Ask::Settings { .. } => Vec::new(),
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

/// Runs the `blokctl` of the plan's own release, or this one, in its copy of the project.
async fn blokctl(draft: &Draft, args: &[String]) -> Result<child::Said, BlokError> {
    let newer = draft.dir().join(NEWER);
    let exe = if newer.is_file() {
        newer
    } else {
        std::env::current_exe().map_err(|e| cli_io("find blokctl", &e))?
    };
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    child::blokctl(&exe, &draft.app(), &args, "", LIMIT).await
}

/// Fetches the release an upgrade goes to, checked against its SHA-256, into the plan's folder.
/// `None`: this `blokctl` is the one, also when nobody can say, as in the terminal.
async fn fetch(draft: &Draft, to: Option<&str>) -> Result<Option<String>, BlokError> {
    let client = self_update::http_client()?;
    let release = match self_update::resolve(&client, to).await {
        Err(_) if to.is_none() => return Ok(None),
        found => found?,
    };
    let current = self_update::current();
    if current.as_ref() == Some(&release.version) {
        return Ok(None);
    }
    if current.is_some_and(|current| current > release.version) {
        let why = format!("This is BLOK {CURRENT}, newer than {}.", release.version);
        return Err(refuse(
            "upgrade_would_downgrade",
            ErrorCategory::Validation,
            why,
        ));
    }
    let binary = self_update::fetched(&client, &release).await?;
    let path = draft.dir().join(NEWER);
    let kept = std::fs::write(&path, binary).and_then(|()| self_update::make_executable(&path));
    kept.map_err(|e| cli_io("keep the new blokctl", &e))?;
    Ok(Some(release.version.to_string()))
}

/// The two texts of a file with conflicts: with the project's side of each, and the release's.
fn sides(text: &str) -> Option<(String, String)> {
    let (mut mine, mut theirs) = (String::new(), String::new());
    let (mut side, mut found) = (0, false);
    for line in text.split_inclusive('\n') {
        match line.trim_end() {
            "<<<<<<< yours" => (side, found) = (1, true),
            "=======" if side == 1 => side = 2,
            ">>>>>>> upstream" if side == 2 => side = 0,
            _ => {
                if side != 2 {
                    mine.push_str(line);
                }
                if side != 1 {
                    theirs.push_str(line);
                }
            }
        }
    }
    found.then_some((mine, theirs))
}

/// Whether two versions of `change` still wait for a person to choose.
fn open_conflict(change: &Change) -> Option<(String, String)> {
    sides(std::str::from_utf8(change.after.as_ref()?).ok()?)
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
        if let Some(wrong) = observability_files::wrong(&path, &written.text) {
            let why = format!("{path}: {wrong}");
            return Err(refuse("invalid_file", ErrorCategory::Validation, why));
        }
        crate::inside::write(&draft.app(), &path, &written.text)?;
    }
    Ok(())
}

/// Puts the plan's newer `blokctl` in the place of this one. The process goes on as it was until it
/// starts again.
fn install(draft: &Draft) -> Result<(), BlokError> {
    let newer = draft.dir().join(NEWER);
    let bytes = std::fs::read(&newer).map_err(|e| cli_io("read the new blokctl", &e))?;
    let exe = std::env::current_exe().and_then(|exe| exe.canonicalize());
    let exe = exe.map_err(|e| cli_io("find blokctl", &e))?;
    self_update::replace_binary(&exe, &bytes)?;
    std::fs::remove_file(newer).map_err(|e| cli_io("clean up", &e))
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

fn in_state(plan: &Plan, wanted: State) -> Result<(), BlokError> {
    if plan.state == wanted {
        return Ok(());
    }
    let state = json!(plan.state);
    let why = format!("This plan is {}.", state.as_str().unwrap_or_default());
    Err(refuse("plan_state", ErrorCategory::Conflict, why))
}

/// Refused while a file has two versions: markers in the project would stop the app.
fn all_chosen(changes: &[Change]) -> Result<(), BlokError> {
    let open = changes.iter().filter(|c| open_conflict(c).is_some());
    let files: Vec<&str> = open.map(|change| change.path.as_str()).collect();
    if files.is_empty() {
        return Ok(());
    }
    let why = format!(
        "Choose between the two versions first: {}.",
        files.join(", ")
    );
    let error = refuse("unresolved", ErrorCategory::Conflict, why);
    Err(error.with_details(json!({ "files": files })))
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
        // What `blokctl` keeps for itself goes with them, and is nobody's to read.
        let theirs = |change: &&Change| !change.path.starts_with(".blok/");
        let files: Vec<Value> = changes
            .iter()
            .filter(theirs)
            .map(|change| {
                let hash = change.after.as_deref().map(blok_registry::compute_digest);
                let from = origins
                    .get(&change.path)
                    .filter(|(_, own)| hash.is_some_and(|hash| hash.to_string() == *own));
                json!({
                    "file": change.path, "change": change.what(), "lines": lines(change),
                    // Ready-made, as it was published.
                    "from": from.map(|(name, _)| name),
                    "conflict": open_conflict(change).is_some(),
                })
            })
            .collect();
        let mut out = json!(plan);
        out["files"] = json!(files);
        let proposed = changes.iter().filter(|change| change.after.is_some());
        let proposed = proposed.filter_map(|change| change.path.strip_prefix(PROPOSED));
        out["proposed"] = json!(proposed.collect::<Vec<_>>());
        let packages = changes.iter().any(|change| change.path == "package.json");
        out["installPackages"] = json!(packages);
        Ok(out)
    }

    async fn run(&self, draft: &Draft, ask: Ask) -> Result<(Value, String), BlokError> {
        let mut kept = json!(ask);
        let Some(args) = command(&ask) else {
            match &ask {
                Ask::Write { files } => {
                    write(draft, files)?;
                    kept["files"] = json!(files.keys().collect::<Vec<_>>());
                }
                Ask::Settings { set } => studio_settings::write(&draft.app(), set)?,
                _ => {}
            }
            return Ok((kept, String::new()));
        };
        let said = blokctl(draft, &args).await?;
        if !said.ok {
            let error = error_of(&said);
            // What it left for a person is what the plan shows.
            let shown = ["upgrade_conflicts", "upgrade_broke_check"];
            if !shown.contains(&error.code.as_str()) {
                return Err(error);
            }
        }
        // It names files by where the copy is.
        let here = format!("{}/", draft.app().display());
        Ok((kept, said.all().replace(&here, "")))
    }

    async fn check(draft: &Draft) -> Result<Value, BlokError> {
        let args = ["check".to_owned(), "--json".to_owned()];
        let said = blokctl(draft, &args).await?;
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
        in_state(&plan, from)?;
        let config = studio_settings::file(&self.root);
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
        let after = studio_settings::file(&self.root);
        out["restart"] = json!(studio_settings::needs_restart(&config, &after));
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
            let release = match &ask {
                Ask::Upgrade { to } => fetch(&draft, to.as_deref()).await?,
                _ => None,
            };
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
                release,
            };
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
            "conflict": open_conflict(change).map(|(mine, theirs)| json!({ "mine": mine, "theirs": theirs })),
        }))
    }

    async fn edit(&self, id: String, file: String, text: String) -> Result<Value, BlokError> {
        let _one = self.one.lock().await;
        let (draft, mut plan) = self.open(&id)?;
        in_state(&plan, State::Waiting)?;
        let changes = draft.changes()?;
        let ours = |c: &&Change| c.path == file && !file.starts_with(".blok/");
        if changes.iter().find(ours).is_none() {
            let why = format!("This plan leaves {file} as it is.");
            return Err(refuse("not_found", ErrorCategory::NotFound, why));
        }
        if text.len() > policy::MAX_FILE {
            let why = format!("{file} is over 512 KiB.");
            return Err(refuse("file_too_large", ErrorCategory::Validation, why));
        }
        crate::inside::write(&draft.app(), &file, &text)?;
        plan.check = Self::check(&draft).await?;
        Self::save(&draft, &plan)?;
        Self::shown(&draft, &plan)
    }

    async fn apply(&self, id: String) -> Result<Value, BlokError> {
        let write = |draft: &Draft| {
            let changes = draft.changes()?;
            all_chosen(&changes)?;
            let conflicts = draft.conflicts(&changes)?;
            if conflicts.is_empty() {
                draft.apply().map(Ok)
            } else {
                Ok(Err(conflicts))
            }
        };
        let turned = (State::Waiting, State::Applied);
        let mut out = self.turn(&id, turned, write).await?;
        let (draft, plan) = self.open(&id)?;
        draft.shrink()?;
        if plan.release.is_some() {
            // The project is on the new release already: without its `blokctl`, say so.
            let installed = install(&draft);
            out["blokctl"] = match &installed {
                Ok(()) => json!({ "installed": true }),
                Err(e) => json!({ "installed": false, "why": e.message }),
            };
            if let Some(restart) = out["restart"].as_array_mut() {
                restart.push(json!("blok"));
            }
        }
        Ok(out)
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
