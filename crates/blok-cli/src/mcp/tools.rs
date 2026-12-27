//! The tools of `blokctl mcp`, described in `tools.json`. They read the project, write drafts and
//! run `blokctl` there. None applies a draft, publishes, or reads a connection's value.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use blok_domain::{BlokError, Trigger};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::{Mutex, OnceCell};

use super::{Answer, answer, child, guide, runs};
use crate::commands::catalog::{Catalog, cmd_catalog_search};
use crate::commands::node_catalog::published_contract;
use crate::commands::workflow_test::workflow_test_path;
use crate::draft::{Draft, Proposed, digest, list, refused};
use crate::project::{ConnectionSecretsFile, LoadedProject, load_project_units};

const DESCRIBED: &str = include_str!("tools.json");
/// The longest answer: past it an agent's context fills with what it did not ask for.
const MAX_ANSWER: usize = 60_000;
const CHECK: Duration = Duration::from_mins(5);
const TEST: Duration = Duration::from_mins(20);
const RUN: Duration = Duration::from_mins(2);

pub(crate) struct Tools {
    project: PathBuf,
    allow_code: bool,
    app: runs::App,
    exe: PathBuf,
    /// The catalog's folder, fetched the first time a tool needs it.
    catalog: OnceCell<PathBuf>,
    /// One tool at a time: two would write one draft, or build in one folder, at once.
    turn: Mutex<()>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InDraft {
    draft: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MaybeDraft {
    draft: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Files {
    draft: String,
    folder: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OneFile {
    draft: String,
    path: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteFile {
    draft: String,
    path: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditFile {
    draft: String,
    path: String,
    old: String,
    new: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Add {
    draft: String,
    kind: Kind,
    name: String,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Kind {
    Connector,
    Node,
    Block,
    Recipe,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Test {
    draft: String,
    filter: Option<String>,
    faults: Option<Faults>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Faults {
    workflow: String,
    input: Option<Value>,
    auth: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Propose {
    draft: String,
    title: String,
    description: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Contract {
    id: String,
    draft: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListRuns {
    workflow: Option<String>,
    #[serde(default)]
    failed: bool,
}

/// The arguments of a tool, or what is wrong with them.
fn args<T: DeserializeOwned>(given: Value) -> Result<T, BlokError> {
    let given = if given.is_null() { json!({}) } else { given };
    serde_json::from_value(given).map_err(|e| refused("invalid_arguments", e.to_string()))
}

impl Tools {
    pub(crate) fn new(project: &Path, app: &str, allow_code: bool) -> Result<Self, BlokError> {
        let io = |e: std::io::Error| crate::project::cli_io("open the project", &e);
        Ok(Self {
            project: project.canonicalize().map_err(io)?,
            allow_code,
            app: runs::App::new(app)?,
            exe: std::env::current_exe().map_err(io)?,
            catalog: OnceCell::new(),
            turn: Mutex::new(()),
        })
    }

    pub(super) fn described() -> Value {
        serde_json::from_str(DESCRIBED).unwrap_or(Value::Null)
    }

    pub(crate) async fn call(&self, name: &str, given: Value) -> Answer {
        let _turn = self.turn.lock().await;
        self.answer(name, given)
            .await
            .map(short)
            .map_err(|mut err| {
                err.message = short(err.message);
                err
            })
    }

    async fn answer(&self, name: &str, given: Value) -> Answer {
        match name {
            "guide" => guide::read(given["topic"].as_str()),
            "project_overview" => self.overview(&args(given)?),
            "search_catalog" => {
                self.search(given["words"].as_str().unwrap_or_default())
                    .await
            }
            "node_contract" => self.contract(args(given)?).await,
            "start_draft" => self.start(given["name"].as_str().unwrap_or_default()),
            "list_files" => self.files(args(given)?),
            "read_file" => {
                let ask: OneFile = args(given)?;
                self.draft(&ask.draft)?.read(&ask.path)
            }
            "write_file" => {
                let ask: WriteFile = args(given)?;
                self.write(&ask.draft, &ask.path, Some(&ask.content))
            }
            "edit_file" => self.edit(&args(given)?),
            "delete_file" => {
                let ask: OneFile = args(given)?;
                self.write(&ask.draft, &ask.path, None)
            }
            "add_from_catalog" => self.add(args(given)?).await,
            "check" => {
                let ask: InDraft = args(given)?;
                self.check(&self.draft(&ask.draft)?).await
            }
            "test" => self.test(args(given)?).await,
            "run_workflow" => self.run(given).await,
            "list_runs" => {
                let ask: ListRuns = args(given)?;
                self.app.list(ask.workflow.as_deref(), ask.failed).await
            }
            "read_run" => {
                self.app
                    .read(given["run"].as_str().unwrap_or_default())
                    .await
            }
            "show_changes" => {
                let ask: InDraft = args(given)?;
                let review = self.draft(&ask.draft)?.review()?;
                Ok(if review.is_empty() {
                    "The draft changes nothing yet.".to_owned()
                } else {
                    review
                })
            }
            "propose_change" => self.propose(args(given)?).await,
            "discard_draft" => {
                let ask: InDraft = args(given)?;
                self.draft(&ask.draft)?.discard()?;
                Ok(format!("Deleted the draft {}.", ask.draft))
            }
            other => Err(refused(
                "no_such_tool",
                format!("There is no tool \"{other}\"."),
            )),
        }
    }

    fn draft(&self, name: &str) -> Result<Draft, BlokError> {
        Draft::open(&self.project, name)
    }

    /// The draft's folder, or the project's own.
    fn folder(&self, draft: Option<&str>) -> Result<PathBuf, BlokError> {
        draft.map_or_else(
            || Ok(self.project.clone()),
            |name| Ok(self.draft(name)?.app()),
        )
    }

    fn overview(&self, ask: &MaybeDraft) -> Answer {
        let dir = self.folder(ask.draft.as_deref())?;
        let loaded = load_project_units(&dir)?;
        let config: Value = std::fs::read_to_string(dir.join("blok.json"))
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let workflows: Vec<Value> = loaded
            .workflows
            .iter()
            .map(|(id, wf)| {
                json!({
                    "id": id,
                    "file": loaded.workflow_paths.get(id).map(|p| shown(&dir, p)),
                    "description": wf.description,
                    "trigger": wf.trigger.as_ref().map(triggers),
                })
            })
            .collect();
        // The names alone: a connection's fields stay with the person.
        let connections = ConnectionSecretsFile::load_or_default(&self.project)
            .map(|file| file.connections.into_keys().collect::<Vec<_>>())
            .unwrap_or_default();
        let nodes = |keep: &dyn Fn(&str) -> bool| -> Vec<&String> {
            loaded.contracts.keys().filter(|id| keep(id)).collect()
        };
        Ok(json!({
            "name": config["name"],
            "runtimes": config["runtimes"],
            "workflows": workflows,
            "nodes": nodes(&|_| true),
            "queries": loaded.queries.keys().collect::<Vec<_>>(),
            "templates": loaded.templates.keys().collect::<Vec<_>>(),
            "connections": connections,
            "drafts": list(&self.project)?,
            "mayWriteCode": self.allow_code,
        })
        .to_string())
    }

    /// The catalog on disk.
    async fn catalog(&self) -> Result<&Path, BlokError> {
        let fetched = self.catalog.get_or_try_init(|| async {
            tokio::task::spawn_blocking(|| Catalog::open(None, None).map(|found| found.root))
                .await
                .map_err(|e| BlokError::unexpected(e.to_string(), "cli.mcp"))?
        });
        fetched.await.map(PathBuf::as_path)
    }

    /// Whether the project could bring `name` from BLOK or its catalog; an error when nobody can
    /// tell.
    pub(crate) async fn offers(&self, kind: Kind, name: &str) -> Result<bool, BlokError> {
        if matches!(kind, Kind::Block) {
            let blocks = blok_registry::builtin_block_catalog();
            return Ok(blocks.iter().any(|block| block.name == name));
        }
        let catalog = Catalog::open(self.catalog().await?.to_str(), None)?;
        let is_it = |entry: &Value| entry["name"] == name;
        Ok(match kind {
            Kind::Connector => catalog.connectors.iter().any(is_it),
            Kind::Recipe => catalog.recipes.iter().any(is_it),
            _ => published_contract(&catalog, name).is_some(),
        })
    }

    async fn search(&self, words: &str) -> Answer {
        let words: Vec<String> = words.split_whitespace().map(str::to_lowercase).collect();
        if words.is_empty() {
            return Err(refused(
                "invalid_arguments",
                "Say what to look for in \"words\".",
            ));
        }
        let mut out = String::new();
        let has = |text: &str| {
            let text = text.to_lowercase();
            words.iter().all(|w| text.contains(w))
        };
        for c in blok_engine::system_contracts() {
            let about = c.description;
            if has(&format!("{} {about}", c.id)) {
                let first = about.split(". ").next().unwrap_or_default();
                let _ = writeln!(out, "built in: {}  {first}", c.id);
            }
        }
        for block in blok_registry::builtin_block_catalog() {
            if has(&format!("{} {}", block.name, block.description)) {
                let _ = writeln!(out, "block: {}  {}", block.name, block.description);
            }
        }
        match self.catalog().await {
            Ok(root) => {
                let found = cmd_catalog_search(&words, root.to_str())?;
                // Its last line names commands, and its empty answer the folder.
                let lines = found
                    .lines()
                    .filter(|l| !l.starts_with("Add one with") && !l.starts_with("Nothing in "));
                lines.for_each(|line| {
                    let _ = writeln!(out, "{line}");
                });
            }
            Err(err) => {
                let _ = writeln!(out, "The catalog could not be read: {}", err.message);
            }
        }
        if out.is_empty() {
            return Ok("Nothing matches. Try one word, or the service's name.".to_owned());
        }
        Ok(out)
    }

    async fn contract(&self, ask: Contract) -> Answer {
        let built_in = blok_engine::system_contracts()
            .into_iter()
            .find(|c| c.id == ask.id);
        if let Some(found) = built_in {
            return Ok(json!({ "from": "BLOK itself", "contract": found }).to_string());
        }
        let loaded = load_project_units(&self.folder(ask.draft.as_deref())?);
        // A draft with a mistake in a workflow still has its nodes to look up in the catalog.
        if let Some(found) = loaded.ok().and_then(|mut l| l.contracts.remove(&ask.id)) {
            return Ok(json!({ "from": "the project", "contract": found }).to_string());
        }
        let root = self.catalog().await?;
        let catalog = Catalog::open(root.to_str(), None)?;
        published_contract(&catalog, &ask.id)
            .map(|found| found.to_string())
            .ok_or_else(|| {
                refused(
                    "no_such_node",
                    format!(
                        "There is no node {}. Find its id with search_catalog.",
                        ask.id
                    ),
                )
            })
    }

    fn start(&self, name: &str) -> Answer {
        let draft = Draft::start(&self.project, name)?;
        Ok(format!(
            "Made the draft {} with {} files. Write in it, then check, test and propose_change.",
            draft.name,
            draft.files()?.len()
        ))
    }

    fn files(&self, ask: Files) -> Answer {
        let folder = ask.folder.unwrap_or_default();
        let folder = folder.trim_matches('/');
        let files = self.draft(&ask.draft)?.files()?;
        let inside = |file: &&String| {
            folder.is_empty()
                || file
                    .strip_prefix(folder)
                    .is_some_and(|rest| rest.starts_with('/'))
        };
        let listed: Vec<&str> = files.iter().filter(inside).map(String::as_str).collect();
        Ok(if listed.is_empty() {
            "No file there.".to_owned()
        } else {
            listed.join("\n")
        })
    }

    fn write(&self, draft: &str, path: &str, text: Option<&str>) -> Answer {
        let path = self.draft(draft)?.write(path, text, self.allow_code)?;
        Ok(match text {
            Some(_) => format!("Wrote {path}."),
            None => format!("Deleted {path}."),
        })
    }

    fn edit(&self, ask: &EditFile) -> Answer {
        let text = self.draft(&ask.draft)?.read(&ask.path)?;
        let times = if ask.old.is_empty() {
            0
        } else {
            text.matches(&ask.old).count()
        };
        if times != 1 {
            let message = format!(
                "The old text is in {} {times} times, and must be there once.",
                ask.path
            );
            return Err(refused("no_single_match", message));
        }
        let text = text.replacen(&ask.old, &ask.new, 1);
        self.write(&ask.draft, &ask.path, Some(&text))
    }

    async fn blokctl(
        &self,
        dir: &Path,
        args: &[&str],
        limit: Duration,
    ) -> Result<child::Said, BlokError> {
        child::blokctl(&self.exe, dir, args, "", limit).await
    }

    async fn add(&self, ask: Add) -> Answer {
        let draft = self.draft(&ask.draft)?;
        let fits = |c: char| c.is_ascii_alphanumeric() || "-_/@.".contains(c);
        if ask.name.is_empty() || ask.name.starts_with('-') || !ask.name.chars().all(fits) {
            return Err(refused(
                "invalid_arguments",
                "Take the name from search_catalog.",
            ));
        }
        let name = ask.name.as_str();
        let args: Vec<&str> = match ask.kind {
            Kind::Connector => vec!["add", "connector", name],
            Kind::Node => vec!["node", "add", name],
            Kind::Recipe => vec!["add", "recipe", name],
            Kind::Block => vec!["add", "block", name, "--db", "sql"],
        };
        let package = draft.app().join("package.json");
        let before = std::fs::read(&package).ok();
        let said = self.blokctl(&draft.app(), &args, CHECK).await?;
        if !said.ok {
            return Err(refused("not_added", said.all()));
        }
        let mut out = said.all();
        if std::fs::read(&package).ok() != before {
            let installed = child::install_packages(&draft.app()).await;
            out.push_str(match installed {
                Ok(done) if done.ok => "\nInstalled its packages in the draft.",
                _ => "\nIts packages could not be installed here, so its tests may fail until the person runs `bun install`.",
            });
        }
        Ok(out)
    }

    /// `check`, and what `doctor` finds in the reuse of nodes and the shape of workflows.
    async fn check(&self, draft: &Draft) -> Answer {
        let checked = self.blokctl(&draft.app(), &["check"], CHECK).await?;
        if !checked.ok {
            return Err(refused("check_failed", checked.all()));
        }
        let mut out = checked.all();
        for lint in ["--reuse", "--workflows"] {
            let said = self.blokctl(&draft.app(), &["doctor", lint], CHECK).await?;
            if !said.ok {
                let _ = write!(out, "\n\nTo improve (doctor {lint}):\n{}", said.all());
            }
        }
        Ok(out)
    }

    async fn test(&self, ask: Test) -> Answer {
        let app = self.draft(&ask.draft)?.app();
        let input = ask
            .faults
            .as_ref()
            .and_then(|f| f.input.as_ref())
            .map(Value::to_string);
        let mut args = vec!["test"];
        if let Some(faults) = &ask.faults {
            args.extend(["--faults", &faults.workflow]);
            args.extend(input.iter().flat_map(|i| ["--input", i.as_str()]));
            args.extend(faults.auth.iter().flat_map(|a| ["--auth", a.as_str()]));
        }
        args.extend(ask.filter.iter().flat_map(|f| ["--", f.as_str()]));
        let said = self.blokctl(&app, &args, TEST).await?;
        if said.ok {
            Ok(said.all())
        } else {
            Err(refused("tests_failed", said.all()))
        }
    }

    async fn run(&self, mut given: Value) -> Answer {
        let name = given.as_object_mut().and_then(|g| g.remove("draft"));
        let draft = self.draft(name.as_ref().and_then(Value::as_str).unwrap_or_default())?;
        let ask: answer::Ask = args(given)?;
        let input = serde_json::to_string(&ask)
            .map_err(|e| BlokError::unexpected(e.to_string(), "cli.mcp"))?;
        let args = ["mcp", "answer"];
        let said = child::blokctl(&self.exe, &draft.app(), &args, &input, RUN).await?;
        if !said.ok {
            return Err(refused("not_run", said.all()));
        }
        // A node may print too: the answer is the last line.
        Ok(said
            .out
            .trim_end()
            .lines()
            .last()
            .unwrap_or_default()
            .to_owned())
    }

    async fn propose(&self, ask: Propose) -> Answer {
        if ask.title.trim().is_empty() || ask.title.contains('\n') {
            return Err(refused(
                "invalid_arguments",
                "The title is one line that says what the change does.",
            ));
        }
        let draft = self.draft(&ask.draft)?;
        let changes = draft.changes()?;
        if changes.is_empty() {
            return Err(refused(
                "nothing_to_propose",
                "The draft changes nothing yet.",
            ));
        }
        let touched: BTreeSet<&str> = changes.iter().map(|c| c.path.as_str()).collect();
        let checked = self.check(&draft).await?;
        let loaded = load_project_units(&draft.app())?;
        let bare = untested(&draft.app(), &loaded, &touched);
        if !bare.is_empty() {
            let message = format!(
                "These routes changed and have no test beside them: {}. Write <name>.test.json with a case for what should work and one for what should be refused.",
                bare.join(", ")
            );
            return Err(refused("untested_route", message));
        }
        let tested = self.blokctl(&draft.app(), &["test"], TEST).await?;
        if !tested.ok {
            return Err(refused("tests_failed", tested.all()));
        }
        let mut card = draft.card()?;
        card.proposed = Some(Proposed {
            title: ask.title,
            description: ask.description,
            digest: digest(&draft.changes()?),
            notes: notes(&touched),
        });
        draft.save(&card)?;
        Ok(format!(
            "The draft {name} passed check and its tests, and waits for a person. They see it with `blokctl mcp diff {name}` and bring it in with `blokctl mcp apply {name}`. It is not in the project and nothing was published.\n\n{checked}",
            name = draft.name
        ))
    }
}

/// What a person should look at first in a change.
fn notes(changed: &BTreeSet<&str>) -> Vec<String> {
    let some = |found: &dyn Fn(&str) -> bool| changed.iter().any(|path| found(path));
    let code = |p: &str| {
        let data = [".json", ".sql", ".md", ".html", ".txt"];
        p.starts_with("nodes/") && !data.iter().any(|end| p.ends_with(end))
    };
    let mut notes = Vec::new();
    if some(&code) {
        notes.push(
            "It adds or changes the code of nodes. Read the ones that are not from the catalog."
                .to_owned(),
        );
    }
    if some(&|p| p.starts_with("migrations/")) {
        notes.push(
            "It has migrations, which run on your database when the app next starts.".to_owned(),
        );
    }
    if some(&|p| p == "blok.json" || p == "package.json") {
        notes.push("It changes blok.json or package.json.".to_owned());
    }
    notes
}

/// The changed routes with no test case that expects anything.
fn untested(dir: &Path, loaded: &LoadedProject, changed: &BTreeSet<&str>) -> Vec<String> {
    let has_case = |path: &Path| {
        let test = workflow_test_path(path).and_then(|p| std::fs::read_to_string(p).ok());
        let test: Value = test
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        let cases = test["cases"].as_array().cloned().unwrap_or_default();
        cases
            .iter()
            .any(|c| c["expect"].as_object().is_some_and(|e| !e.is_empty()))
    };
    let route = |id: &String| {
        let found = loaded.workflows.iter().find(|(own, _)| own == id);
        found.is_some_and(|(_, wf)| wf.trigger.as_ref().is_some_and(|t| t.http.is_some()))
    };
    loaded
        .workflow_paths
        .iter()
        .filter(|(id, path)| {
            changed.contains(shown(dir, path).as_str()) && route(id) && !has_case(path)
        })
        .map(|(_, path)| shown(dir, path))
        .collect()
}

fn shown(dir: &Path, path: &Path) -> String {
    let rel = path.strip_prefix(dir).unwrap_or(path);
    rel.to_string_lossy().replace('\\', "/")
}

/// A trigger in a line: what starts the workflow.
fn triggers(trigger: &Trigger) -> Value {
    let mut said = serde_json::to_value(trigger).unwrap_or_default();
    if let Some(http) = said.get_mut("http") {
        *http =
            json!({ "method": http["method"], "path": http["path"], "auth": http["auth"]["mode"] });
    }
    said
}

fn short(mut text: String) -> String {
    if text.len() > MAX_ANSWER {
        let mut end = MAX_ANSWER;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let left = text.len() - end;
        text.truncate(end);
        let _ = write!(
            text,
            "\n... {left} bytes more. Ask for less: one folder, one file, a filter."
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::DESCRIBED;

    #[test]
    fn every_tool_says_what_it_takes_and_whether_it_changes_anything() {
        let tools: Vec<Value> = serde_json::from_str(DESCRIBED).unwrap();
        assert!(tools.len() > 15);
        for tool in tools {
            let name = tool["name"].as_str().unwrap();
            assert!(tool["description"].as_str().unwrap().len() > 20, "{name}");
            assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{name}");
            assert!(tool["annotations"]["readOnlyHint"].is_boolean(), "{name}");
            for word in ["apply", "publish", "deploy", "connection"] {
                assert!(!name.contains(word), "{name}");
            }
        }
    }
}
