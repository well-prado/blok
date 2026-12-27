//! The workflow files of a project as Studio edits them under `blokctl dev` (BLOK-442): the file is
//! the truth, a draft waits in `.blok/studio/drafts/`, and the drawing is in `studio/layout/`,
//! outside `workflows/`, where everything is a workflow.

mod moving;
mod trouble;

use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use blok_domain::{BlokError, ErrorCategory};
use blok_server::studio_api::files::{
    Action, Change, NotReloaded, ProjectFiles, QueryText, Written,
};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use crate::commands::migrate::checksum;
use crate::commands::workflow_test::{WorkflowTestCase, read_workflow_test, workflow_test_path};
use crate::project::{cli_io, is_workflow_test_file};

const NODE: &str = "studio.files";
pub(crate) const DRAFTS: &str = ".blok/studio/drafts";
pub(crate) const LAYOUT: &str = "studio/layout";
/// Where `blokctl` and the person's own tools read the key of the running `dev`.
const KEY_FILE: &str = ".blok/studio.secret.json";
/// What stays on this computer: every secret, the drafts and the trash.
const NOT_FOR_GIT: [&str; 2] = [".blok/*.secret.json", ".blok/studio/"];
/// A browser that was just opened asks for the page at once.
const TICKET_LASTS: Duration = Duration::from_mins(1);
/// A drawing larger than this is not one.
const LAYOUT_MOST: usize = 1024 * 1024;

pub(crate) struct Files {
    root: PathBuf,
    key: String,
    /// One change at a time: each compares the file with what the person saw, then writes.
    one: Mutex<()>,
    /// Tickets to open Studio with, until when each is good.
    tickets: Mutex<Vec<(String, Instant)>>,
    /// What did not reload, by what was reloading: the engine or a language.
    trouble: Mutex<BTreeMap<String, NotReloaded>>,
    /// Why the pages' dev server did not start.
    client_off: OnceLock<String>,
}

/// What a running `dev` left for `blokctl` and the person's own tools.
#[derive(Serialize, Deserialize)]
pub(crate) struct Kept {
    pub key: String,
    /// Where it answers, once it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// The key of the last `dev` that ran in `dir`, which may have ended.
pub(crate) fn kept_key(dir: &Path) -> Option<Kept> {
    let raw = std::fs::read_to_string(dir.join(KEY_FILE)).ok()?;
    serde_json::from_str(&raw).ok()
}

/// Keeps the secrets, the drafts and the trash out of the project's Git. A folder that is not one of
/// Git's gets no `.gitignore` of ours.
fn keep_out_of_git(root: &Path) -> Result<(), BlokError> {
    const WHOLE: [&str; 5] = [".blok", ".blok/", "/.blok", "/.blok/", ".blok/*"];
    let path = root.join(".gitignore");
    let known = read(&path)?;
    if known.is_none() && !root.join(".git").exists() {
        return Ok(());
    }
    let mut text = known.unwrap_or_default();
    let has = |text: &str, line: &str| text.lines().any(|l| l.trim() == line);
    if WHOLE.iter().any(|line| has(&text, line)) {
        return Ok(());
    }
    let before = text.len();
    for line in NOT_FOR_GIT {
        if has(&text, line) {
            continue;
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(line);
        text.push('\n');
    }
    if text.len() == before {
        return Ok(());
    }
    std::fs::write(&path, text).map_err(|e| cli_io("write .gitignore", &e))
}

/// Names a `dev` by its key without giving it away.
pub(crate) fn instance_of(key: &str) -> String {
    let mut digest = checksum(&format!("blok-studio:{key}"));
    digest.truncate(16);
    digest
}

fn random_word() -> Result<String, BlokError> {
    let mut random = [0_u8; 32];
    let filled = SystemRandom::new().fill(&mut random);
    filled.map_err(|_| BlokError::unexpected("No randomness for a key.", NODE))?;
    Ok(random.iter().fold(String::new(), |mut hex, byte| {
        let _ = std::fmt::Write::write_fmt(&mut hex, format_args!("{byte:02x}"));
        hex
    }))
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Draft {
    /// The hash of the file it was made from; `None`: the file is new.
    base: Option<String>,
    text: String,
    saved_at_ms: i64,
    /// The queries written with it.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    queries: BTreeMap<String, QueryText>,
}

impl Draft {
    /// What names this draft, its queries included.
    fn hash(&self) -> String {
        if self.queries.is_empty() {
            return checksum(&self.text);
        }
        checksum(&format!("{}\n{}", self.text, json!(self.queries)))
    }
}

/// The file of a query, when its name is made of plain names.
fn query_file(name: &str) -> Result<String, BlokError> {
    let plain = |part: &str| {
        let known = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
        !part.is_empty() && part.chars().all(known)
    };
    if name.split('/').all(plain) {
        return Ok(format!("queries/{name}.sql"));
    }
    let why = format!("\"{name}\" is no name for a query. Write it as orders/one.");
    Err(refuse("bad_query_name", ErrorCategory::Validation, why))
}

fn refuse(code: &str, category: ErrorCategory, why: String) -> BlokError {
    BlokError::new(code, why, NODE, category)
}

fn conflict(code: &str, why: String) -> BlokError {
    refuse(code, ErrorCategory::Conflict, why)
}

fn invalid(why: String) -> BlokError {
    BlokError::invalid_input(why, NODE)
}

/// The text of a file, `None` when there is none.
fn read(path: &Path) -> Result<Option<String>, BlokError> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(cli_io(&format!("read {}", path.display()), &e)),
    }
}

/// Whether `file` is a path of plain names in `workflows/`, written with `/`.
fn in_workflows(file: &str) -> bool {
    let plain = |part: Component<'_>| match part {
        Component::Normal(name) => name.to_str().is_some_and(|name| !name.starts_with('.')),
        _ => false,
    };
    let path = Path::new(file);
    !file.contains('\\')
        && path.components().all(plain)
        && path.components().count() > 1
        && path.starts_with("workflows")
}

/// `file` when it is a JSON workflow's.
fn editable(file: &str) -> Result<&str, BlokError> {
    if !in_workflows(file) {
        let why = format!("\"{file}\" is not a file in the workflows/ folder.");
        return Err(invalid(why));
    }
    let path = Path::new(file);
    if path.extension().is_none_or(|e| e != "json") || is_workflow_test_file(path) {
        let why =
            format!("{file} is not a JSON workflow. Studio shows it; edit it in your editor.");
        return Err(refuse("not_editable", ErrorCategory::Validation, why));
    }
    Ok(file)
}

impl Files {
    /// With a new key, left where only this user reads it.
    pub(crate) fn start(project_dir: &Path) -> Result<Self, BlokError> {
        let files = Self {
            root: project_dir.to_path_buf(),
            key: random_word()?,
            one: Mutex::new(()),
            tickets: Mutex::default(),
            trouble: Mutex::default(),
            client_off: OnceLock::new(),
        };
        keep_out_of_git(project_dir)?;
        files.write_key(None)?;
        Ok(files)
    }

    /// Over a copy of the project that no `blokctl dev` runs: no key is left in it.
    pub(crate) fn over(project_dir: &Path) -> Result<Self, BlokError> {
        Ok(Self {
            root: project_dir.to_path_buf(),
            key: random_word()?,
            one: Mutex::new(()),
            tickets: Mutex::default(),
            trouble: Mutex::default(),
            client_off: OnceLock::new(),
        })
    }

    /// Takes a folder of the trash away.
    pub(crate) fn empty(&self, trash: &Path) -> Result<(), BlokError> {
        std::fs::remove_dir_all(self.root.join(trash)).map_err(|e| cli_io("empty the trash", &e))
    }

    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    /// Says where this `dev` answers, for the next `blokctl studio` in the folder.
    pub(crate) fn listens_at(&self, base: &str) -> Result<(), BlokError> {
        self.write_key(Some(base.to_owned()))
    }

    fn write_key(&self, url: Option<String>) -> Result<(), BlokError> {
        let path = crate::inside::guard(&self.root, KEY_FILE)?;
        std::fs::create_dir_all(self.root.join(".blok")).map_err(|e| cli_io("mkdir .blok", &e))?;
        // Made anew, so an older file's permissions do not stay.
        let _ = std::fs::remove_file(&path);
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let io = |e: std::io::Error| cli_io(&format!("write {KEY_FILE}"), &e);
        let mut file = options.open(&path).map_err(io)?;
        let kept = Kept {
            key: self.key.clone(),
            url,
        };
        let text = format!("{}\n", json!(kept));
        std::io::Write::write_all(&mut file, text.as_bytes()).map_err(io)
    }

    fn turn(&self) -> MutexGuard<'_, ()> {
        self.one.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn text(&self, file: &str) -> Result<Option<String>, BlokError> {
        read(&crate::inside::guard(&self.root, file)?)
    }

    /// Writes beside the file, then puts it in its place, so nobody reads half of it.
    fn put(&self, file: &str, text: &str) -> Result<(), BlokError> {
        let path = crate::inside::guard(&self.root, file)?;
        // The file itself, when the project has a link there.
        let path = path.canonicalize().unwrap_or(path);
        let io = |e: std::io::Error| cli_io(&format!("write {file}"), &e);
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
        let fresh = path.with_file_name(format!(".{name}.blok-new"));
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(io)?;
        }
        std::fs::write(&fresh, text).map_err(io)?;
        if let Ok(known) = std::fs::metadata(&path) {
            std::fs::set_permissions(&fresh, known.permissions()).map_err(io)?;
        }
        std::fs::rename(&fresh, &path).map_err(io)
    }

    fn draft_of(&self, file: &str) -> Result<Option<Draft>, BlokError> {
        let Some(raw) = self.text(&format!("{DRAFTS}/{file}"))? else {
            return Ok(None);
        };
        let bad = |e| invalid(format!("The draft in {DRAFTS}/{file} is broken: {e}"));
        serde_json::from_str(&raw).map(Some).map_err(bad)
    }

    /// Refuses to go on over a draft the person did not see.
    fn same_draft(&self, file: &str, seen: Option<&str>) -> Result<(), BlokError> {
        let draft = self.draft_of(file)?.map(|draft| draft.hash());
        if draft.as_deref() == seen {
            return Ok(());
        }
        let why = match draft {
            Some(_) => {
                format!("Another window has a newer draft of {file}. Open it before you go on.")
            }
            None => format!("The draft of {file} is gone: another window saved it or dropped it."),
        };
        Err(conflict("draft_changed", why).with_details(json!({ "draft": draft })))
    }

    fn forget_draft(&self, file: &str) -> Result<(), BlokError> {
        let path = crate::inside::guard(&self.root, &format!("{DRAFTS}/{file}"))?;
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(cli_io("drop the draft", &e)),
            _ => Ok(()),
        }
    }

    /// The files these queries are written to, once none of them changed since it was opened.
    fn queries_to_write<'a>(
        &self,
        queries: &'a BTreeMap<String, QueryText>,
    ) -> Result<Vec<(String, &'a str)>, BlokError> {
        let mut files = Vec::with_capacity(queries.len());
        for (name, query) in queries {
            let file = query_file(name)?;
            let now = self.text(&file)?;
            let hash = now.as_deref().map(checksum);
            if hash != query.base {
                let why = match (&hash, &query.base) {
                    (Some(_), None) => format!("{file} is already there."),
                    (None, _) => format!("{file} is gone: it was moved or deleted."),
                    _ => format!("{file} changed outside this window."),
                };
                let details = json!({ "query": name, "hash": hash, "text": now });
                return Err(conflict("query_changed", why).with_details(details));
            }
            files.push((file, query.text.as_str()));
        }
        Ok(files)
    }

    fn show(&self, file: &str) -> Result<Value, BlokError> {
        let text = self.text(file)?;
        let draft = self.draft_of(file)?;
        if text.is_none() && draft.is_none() {
            let why = format!("There is no {file}.");
            return Err(refuse("file_not_found", ErrorCategory::NotFound, why));
        }
        let hash = text.as_deref().map(checksum);
        let draft = draft.map(|draft| {
            json!({
                "text": draft.text, "hash": draft.hash(), "base": draft.base,
                "savedAtMs": draft.saved_at_ms, "fileChanged": draft.base != hash,
                "queries": draft.queries,
            })
        });
        let editable = editable(file).is_ok();
        Ok(
            json!({ "file": file, "text": text, "hash": hash, "editable": editable, "draft": draft }),
        )
    }
}

/// What the file becomes with `written`.
fn made(file: &str, now: Option<&str>, written: &Written) -> Result<String, BlokError> {
    let not_json = |e| invalid(format!("{file} would not be JSON: {e}"));
    let value: Value = serde_json::from_str(&written.text).map_err(not_json)?;
    if !value.is_object() {
        return Err(invalid(format!("{file} would not be a JSON object.")));
    }
    if written.exact {
        return Ok(written.text.clone());
    }
    // A file that is broken now has nothing to keep.
    let now = now.filter(|now| serde_json::from_str::<Value>(now).is_ok_and(|v| v.is_object()));
    if let Some(now) = now {
        return crate::json_merge::merge(now, &written.text).map_err(not_json);
    }
    let mut text = crate::json_merge::merge("{}\n", &written.text).map_err(not_json)?;
    if value.get("$schema").is_none()
        && let Some(rest) = text.strip_prefix('{')
    {
        let comma = if value.as_object().is_some_and(serde_json::Map::is_empty) {
            "\n"
        } else {
            ","
        };
        text = format!("{{\n  \"$schema\": \"{}\"{comma}{rest}", schema_for(file));
    }
    Ok(text)
}

/// The project's workflow schema from the folder of `file`.
fn schema_for(file: &str) -> String {
    let up = "../".repeat(file.split('/').count().saturating_sub(1));
    format!("{up}.blok/project-workflow.schema.json")
}

impl ProjectFiles for Files {
    fn allows(&self, key: &str) -> bool {
        key.as_bytes().ct_eq(self.key.as_bytes()).into()
    }

    fn client_off(&self) -> Option<String> {
        self.client_off.get().cloned()
    }

    fn not_reloaded(&self) -> Vec<NotReloaded> {
        let trouble = self.trouble.lock().unwrap_or_else(PoisonError::into_inner);
        trouble.values().cloned().collect()
    }

    fn instance(&self) -> String {
        instance_of(&self.key)
    }

    fn ticket(&self) -> Result<String, BlokError> {
        let ticket = random_word()?;
        let mut tickets = self.tickets.lock().unwrap_or_else(PoisonError::into_inner);
        tickets.retain(|(_, until)| *until > Instant::now());
        tickets.push((ticket.clone(), Instant::now() + TICKET_LASTS));
        Ok(ticket)
    }

    fn redeem(&self, ticket: &str) -> Option<String> {
        let mut tickets = self.tickets.lock().unwrap_or_else(PoisonError::into_inner);
        let same =
            |(known, _): &(String, Instant)| known.as_bytes().ct_eq(ticket.as_bytes()).into();
        let (_, until) = tickets.iter().position(same).map(|at| tickets.remove(at))?;
        (until > Instant::now()).then(|| self.key.clone())
    }

    fn open(&self, file: &str) -> Result<Value, BlokError> {
        if !in_workflows(file) {
            return Err(invalid(format!(
                "\"{file}\" is not a file in the workflows/ folder."
            )));
        }
        self.show(file)
    }

    fn save(&self, file: &str, written: &Written) -> Result<Value, BlokError> {
        let file = editable(file)?;
        let _turn = self.turn();
        self.same_draft(file, written.draft.as_deref())?;
        let now = self.text(file)?;
        let hash = now.as_deref().map(checksum);
        if hash != written.base {
            let why = match (&hash, &written.base) {
                (Some(_), None) => format!("{file} is already there."),
                (None, _) => format!("{file} is gone: it was moved or deleted."),
                _ => {
                    format!("{file} changed outside this window. Compare the two before you save.")
                }
            };
            return Err(conflict("file_changed", why).with_details(json!({ "hash": hash })));
        }
        let text = made(file, now.as_deref(), written)?;
        let queries = self.queries_to_write(&written.queries)?;
        // The queries first: the workflow names them.
        for (file, text) in &queries {
            self.put(file, text)?;
        }
        if now.as_deref() != Some(text.as_str()) {
            self.put(file, &text)?;
        }
        self.forget_draft(file)?;
        self.show(file)
    }

    fn case(&self, file: &str, name: &str) -> Result<Value, BlokError> {
        if !in_workflows(file) {
            return Err(invalid(format!(
                "\"{file}\" is not a file in the workflows/ folder."
            )));
        }
        let none = || {
            let why = format!("{file} has no test case \"{name}\".");
            refuse("case_not_found", ErrorCategory::NotFound, why)
        };
        let path = workflow_test_path(&self.root.join(file)).filter(|path| path.is_file());
        let tests = read_workflow_test(&path.ok_or_else(none)?)?;
        let case = tests.cases.into_iter().find(|case| case.name == name);
        serde_json::to_value(case.ok_or_else(none)?.request)
            .map_err(|e| BlokError::unexpected(e.to_string(), "studio.files"))
    }

    fn add_case(&self, file: &str, case: &Value) -> Result<Value, BlokError> {
        if !in_workflows(file) {
            return Err(invalid(format!(
                "\"{file}\" is not a file in the workflows/ folder."
            )));
        }
        let at = workflow_test_path(Path::new(file)).and_then(|at| at.to_str().map(str::to_owned));
        let at = at.ok_or_else(|| invalid(format!("{file} has no name for a test file.")))?;
        // Read as the tests read it, so what they would refuse is never written.
        let new: WorkflowTestCase = serde_json::from_value(case.clone())
            .map_err(|e| invalid(format!("The case is not one of a test file: {e}")))?;
        let _turn = self.turn();
        let now = self.text(&at)?;
        let mut tests = match &now {
            Some(text) => serde_json::from_str::<Value>(text)
                .ok()
                .filter(|_| read_workflow_test(&self.root.join(&at)).is_ok())
                .ok_or_else(|| {
                    let why = format!("{at} is broken. Fix it in your editor first.");
                    conflict("test_file_broken", why)
                })?,
            None => json!({ "cases": [] }),
        };
        let cases = tests
            .as_object_mut()
            .map(|tests| tests.entry("cases").or_insert_with(|| json!([])));
        let Some(Value::Array(cases)) = cases else {
            return Err(conflict("test_file_broken", format!("{at} is broken.")));
        };
        if cases.iter().any(|known| known["name"] == new.name.as_str()) {
            let why = format!("{at} already has a case \"{}\".", new.name);
            return Err(conflict("case_exists", why));
        }
        cases.push(case.clone());
        let made = now.is_none();
        let now = now.unwrap_or_else(|| "{\n  \"cases\": []\n}\n".to_owned());
        let text = crate::json_merge::merge(&now, &tests.to_string())
            .map_err(|e| BlokError::unexpected(e.to_string(), NODE))?;
        self.put(&at, &text)?;
        Ok(json!({ "file": at, "made": made, "hash": checksum(&text) }))
    }

    fn drafts(&self) -> Result<Vec<Value>, BlokError> {
        let mut found = Vec::new();
        let dir = self.root.join(DRAFTS);
        crate::project::collect_files_with_suffix(&dir, ".json", &mut found)?;
        let mut drafts = Vec::new();
        for path in found {
            let Some(file) = moving::from_root(&dir, &path) else {
                continue;
            };
            // A broken draft is said when it is opened, and does not hide the others.
            let Ok(Some(draft)) = self.draft_of(&file) else {
                continue;
            };
            let hash = self.text(&file)?.as_deref().map(checksum);
            drafts.push(json!({
                "file": file, "hash": draft.hash(), "savedAtMs": draft.saved_at_ms,
                "new": draft.base.is_none(), "fileChanged": draft.base != hash,
            }));
        }
        Ok(drafts)
    }

    fn keep_draft(&self, file: &str, written: &Written) -> Result<Value, BlokError> {
        let file = editable(file)?;
        let _turn = self.turn();
        self.same_draft(file, written.draft.as_deref())?;
        let now = self.text(file)?;
        let draft = Draft {
            base: written.base.clone(),
            text: made(file, now.as_deref(), written)?,
            saved_at_ms: chrono::Utc::now().timestamp_millis(),
            queries: written.queries.clone(),
        };
        let raw = serde_json::to_string(&draft)
            .map_err(|e| BlokError::unexpected(e.to_string(), NODE))?;
        self.put(&format!("{DRAFTS}/{file}"), &raw)?;
        self.show(file)
    }

    fn drop_draft(&self, file: &str, draft: &str) -> Result<Value, BlokError> {
        let file = editable(file)?;
        let _turn = self.turn();
        self.same_draft(file, Some(draft))?;
        self.forget_draft(file)?;
        Ok(json!({ "file": file, "draft": null }))
    }

    fn change(&self, change: &Change) -> Result<Value, BlokError> {
        let _turn = self.turn();
        match change.action {
            Action::Move => self.move_to(change),
            Action::Copy => self.copy_to(change),
            Action::Delete => self.delete(change),
        }
    }

    fn layout(&self, file: &str) -> Result<Value, BlokError> {
        let raw = self.text(&layout_file(file)?)?;
        // One that does not read is as if nobody moved a block: BLOK draws it.
        let layout = raw.and_then(|raw| serde_json::from_str::<Value>(&raw).ok());
        Ok(json!({ "file": file, "layout": layout }))
    }

    fn set_layout(&self, file: &str, layout: &Value) -> Result<Value, BlokError> {
        let at = layout_file(file)?;
        let _turn = self.turn();
        if self.text(file)?.is_none() && self.draft_of(file)?.is_none() {
            let why = format!("There is no {file}.");
            return Err(refuse("file_not_found", ErrorCategory::NotFound, why));
        }
        let new = layout.to_string();
        if !layout.is_object() || new.len() > LAYOUT_MOST {
            return Err(invalid(
                "A drawing is a JSON object of up to 1 MiB.".to_owned(),
            ));
        }
        let now = self.text(&at)?.unwrap_or_else(|| "{}\n".to_owned());
        let merged = crate::json_merge::merge(&now, &new);
        // The one there was may be broken.
        let text = merged.unwrap_or_else(|_| format!("{new}\n"));
        self.put(&at, &text)?;
        Ok(json!({ "file": file, "layout": layout }))
    }
}

/// `studio/layout/v1/orders/create/create.json` for `workflows/v1/orders/create/create.json`; a
/// workflow in Rust or TypeScript has one too.
fn layout_file(file: &str) -> Result<String, BlokError> {
    let rest = file
        .strip_prefix("workflows/")
        .filter(|_| in_workflows(file));
    let rest = rest.ok_or_else(|| {
        invalid(format!(
            "\"{file}\" is not a file in the workflows/ folder."
        ))
    })?;
    let rest = rest.strip_suffix(".json").unwrap_or(rest);
    Ok(format!("{LAYOUT}/{rest}.json"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::Files;

    /// BLOK-544: `git add` of a project took the key of its `dev` along.
    #[test]
    fn git_is_told_to_leave_the_key_and_the_drafts() {
        let dir = tempfile::tempdir().unwrap();
        let ignore = dir.path().join(".gitignore");
        Files::start(dir.path()).unwrap();
        assert!(!ignore.exists(), "a folder outside Git gets no file");

        let ours = ".blok/*.secret.json\n.blok/studio/\n";
        std::fs::write(&ignore, "target/").unwrap();
        Files::start(dir.path()).unwrap();
        Files::start(dir.path()).unwrap();
        let text = std::fs::read_to_string(&ignore).unwrap();
        assert_eq!(text, format!("target/\n{ours}"));

        std::fs::write(&ignore, ".blok/\n").unwrap();
        Files::start(dir.path()).unwrap();
        assert_eq!(std::fs::read_to_string(&ignore).unwrap(), ".blok/\n");
    }
}
