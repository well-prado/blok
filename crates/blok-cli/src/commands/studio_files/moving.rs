//! Moving, copying and deleting workflows with all that names them: a move that leaves a caller
//! behind would stop the app.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use blok_domain::{BlokError, ErrorCategory};
use blok_server::studio_api::files::Change;
use serde_json::{Value, json};

use super::{Draft, Files, NODE, conflict, editable, in_workflows, invalid, layout_file, refuse};
use crate::json_merge::{Text, rewrite};
use crate::project::{cli_io, collect_files_with_suffix, workflow_key_from_path};

/// What was deleted, by the time it was: a person may want it back.
const TRASH: &str = ".blok/studio/trash";

/// `path` from the folder `root`, with `/`.
pub(super) fn from_root(root: &Path, path: &Path) -> Option<String> {
    let parts = path.strip_prefix(root).ok()?.iter();
    let parts: Option<Vec<&str>> = parts.map(std::ffi::OsStr::to_str).collect();
    Some(parts?.join("/"))
}

/// `workflows/orders/create@` for the file of any version of it.
fn name_of(file: &str) -> String {
    let key = workflow_key_from_path(Path::new("workflows"), Path::new(file));
    format!("workflows/{key}@")
}

fn split(file: &str) -> (&str, &str) {
    file.rsplit_once('/').unwrap_or(("", file))
}

fn is_json(file: &str) -> bool {
    Path::new(file).extension().is_some_and(|e| e == "json")
}

/// The new id of `text` when it is the id of a workflow that moves.
fn new_id(names: &BTreeMap<String, String>, text: &str) -> Option<String> {
    let (name, version) = text.split_at(text.find('@')? + 1);
    let digits = !version.is_empty() && version.bytes().all(|b| b.is_ascii_digit());
    let new = names.get(name).filter(|_| digits)?;
    Some(format!("{new}{version}"))
}

/// A path relative to the folder of `from`, as the folder of `to` writes it.
fn relative(text: &str, from: &str, to: &str) -> Option<String> {
    if !text.starts_with("../") && !text.starts_with("./") {
        return None;
    }
    let mut at: Vec<&str> = split(from).0.split('/').collect();
    for part in text.split('/') {
        match part {
            "." => {}
            ".." => drop(at.pop()?),
            _ => at.push(part),
        }
    }
    let folder: Vec<&str> = split(to).0.split('/').collect();
    let shared = folder.iter().zip(&at).take_while(|(a, b)| a == b).count();
    let up = "../".repeat(folder.len() - shared);
    let up = if up.is_empty() { "./" } else { &up };
    Some(format!("{up}{}", at.get(shared..)?.join("/")))
}

/// What a move or a delete writes and takes away.
#[derive(Default)]
struct Plan {
    /// File to its new text.
    writes: BTreeMap<String, String>,
    /// Files that go.
    gone: Vec<String>,
    /// Places Studio does not edit: `file:line`.
    by_hand: Vec<String>,
}

impl Files {
    fn all(&self, folder: &str, suffix: &str) -> Result<Vec<String>, BlokError> {
        let mut found: Vec<PathBuf> = Vec::new();
        collect_files_with_suffix(&self.root.join(folder), suffix, &mut found)?;
        Ok(found
            .iter()
            .filter_map(|path| from_root(&self.root, path))
            .collect())
    }

    /// The files of `file`: a folder's, or a workflow's with its test beside it.
    fn files_of(&self, file: &str) -> Result<Vec<String>, BlokError> {
        if !in_workflows(file) {
            return Err(invalid(format!(
                "\"{file}\" is not in the workflows/ folder."
            )));
        }
        let path = crate::inside::guard(&self.root, file)?;
        if path.is_dir() {
            return self.all(file, "");
        }
        editable(file)?;
        if !path.is_file() {
            let why = format!("There is no {file}.");
            return Err(refuse("file_not_found", ErrorCategory::NotFound, why));
        }
        let stem = file.strip_suffix(".json").unwrap_or(file);
        let test = format!("{stem}.test.json");
        let test = Some(test).filter(|test| self.root.join(test).is_file());
        Ok(std::iter::once(file.to_owned()).chain(test).collect())
    }

    /// Each file and where it goes.
    fn moves(&self, change: &Change) -> Result<BTreeMap<String, String>, BlokError> {
        let to = change.to.as_deref().unwrap_or_default();
        let folder = self.root.join(&change.file).is_dir();
        if !in_workflows(to) || (!folder && editable(to).is_err()) {
            return Err(invalid(format!(
                "\"{to}\" is not a place for a workflow. Write \"to\" as workflows/v1/orders/create/create.json."
            )));
        }
        let inside = Path::new(to).starts_with(&change.file);
        if inside {
            return Err(invalid(format!("{} cannot go inside itself.", change.file)));
        }
        let old = change.file.strip_suffix(".json").unwrap_or(&change.file);
        let new = to.strip_suffix(".json").unwrap_or(to);
        let files = self.files_of(&change.file)?;
        let moves: BTreeMap<String, String> = files
            .into_iter()
            .map(|file| {
                let rest = file.strip_prefix(old).unwrap_or_default().to_owned();
                (file, format!("{new}{rest}"))
            })
            .collect();
        for (file, to) in &moves {
            if self.root.join(to).exists() || self.draft_of(to)?.is_some() {
                return Err(conflict("file_exists", format!("{to} is already there.")));
            }
            self.no_draft(file)?;
        }
        Ok(moves)
    }

    fn no_draft(&self, file: &str) -> Result<(), BlokError> {
        if self.draft_of(file)?.is_none() {
            return Ok(());
        }
        let why = format!("{file} has a draft. Save it or drop it first.");
        Err(conflict("has_draft", why))
    }

    pub(super) fn move_to(&self, change: &Change) -> Result<Value, BlokError> {
        let moves = self.moves(change)?;
        let is_workflow = |file: &&String| {
            let file = file.as_str();
            !file.ends_with(".test.json")
                && [".json", ".rs", ".ts"].iter().any(|e| file.ends_with(e))
        };
        let names: BTreeMap<String, String> = moves
            .iter()
            .filter(|(file, _)| is_workflow(file))
            .map(|(file, to)| (name_of(file), name_of(to)))
            .filter(|(old, new)| old != new)
            .collect();
        let mut plan = Plan::default();
        for (file, to) in &moves {
            let text = self.text(file)?.unwrap_or_default();
            let text = if is_json(file) {
                moved(&text, file, to, &names).unwrap_or(text)
            } else {
                text
            };
            plan.writes.insert(to.clone(), text);
            plan.gone.push(file.clone());
            let drawn = layout_file(file)?;
            if is_workflow(&file)
                && let Some(drawing) = self.text(&drawn)?
            {
                plan.writes.insert(layout_file(to)?, drawing);
                plan.gone.push(drawn);
            }
        }
        let mut callers = self.all("workflows", ".json")?;
        callers.push("blok.json".to_owned());
        for file in callers.iter().filter(|file| !moves.contains_key(*file)) {
            let Some(text) = self.text(file)? else {
                continue;
            };
            let renamed = rewrite(&text, &|text| match text {
                Text::Key(text) | Text::Value { text, .. } => new_id(&names, text),
            });
            // A file that is no JSON names nothing yet.
            if let Ok(Some(text)) = renamed {
                plan.writes.insert(file.clone(), text);
            }
        }
        plan.by_hand = self.named_in_code(&names, &moves)?;
        self.carry_out(change, &plan)
    }

    /// Where code names a workflow of `names`.
    fn named_in_code(
        &self,
        names: &BTreeMap<String, String>,
        moves: &BTreeMap<String, String>,
    ) -> Result<Vec<String>, BlokError> {
        let words: Vec<String> = names
            .keys()
            .flat_map(|name| {
                let id = format!("{name}1");
                [
                    name.clone(),
                    blok_lower::rust_path(&id),
                    blok_lower::ts_path(&id),
                ]
            })
            .collect();
        let mut found = Vec::new();
        if words.is_empty() {
            return Ok(found);
        }
        for folder in ["workflows", "nodes"] {
            for file in self.all(folder, "")? {
                if file.starts_with("workflows/") && is_json(&file) {
                    continue;
                }
                // Not a text: a picture, a compiled file.
                let Ok(Some(text)) = self.text(&file) else {
                    continue;
                };
                let file = moves.get(&file).unwrap_or(&file);
                for (line, text) in text.lines().enumerate() {
                    if words.iter().any(|word| names_it(text, word)) {
                        found.push(format!("{file}:{}", line + 1));
                    }
                }
            }
        }
        Ok(found)
    }

    pub(super) fn delete(&self, change: &Change) -> Result<Value, BlokError> {
        let files = self.files_of(&change.file)?;
        let names: BTreeMap<String, String> = files
            .iter()
            .map(|file| (name_of(file), String::new()))
            .collect();
        let gone: BTreeMap<String, String> = files.iter().map(|f| (f.clone(), f.clone())).collect();
        let mut used = self.named_in_code(&names, &gone)?;
        used.retain(|at| !files.iter().any(|f| at.starts_with(&format!("{f}:"))));
        let mut callers = self.all("workflows", ".json")?;
        callers.push("blok.json".to_owned());
        for file in callers.iter().filter(|file| !gone.contains_key(*file)) {
            let text = self.text(file)?.unwrap_or_default();
            let calls = rewrite(&text, &|text| match text {
                Text::Key(text) | Text::Value { text, .. } => new_id(&names, text),
            });
            if matches!(calls, Ok(Some(_))) {
                used.push(file.clone());
            }
        }
        if !used.is_empty() && !change.force && !change.dry_run {
            let why = format!("{} is used by {}.", change.file, used.join(", "));
            return Err(conflict("in_use", why).with_details(json!({ "usedBy": used })));
        }
        let mut plan = Plan {
            by_hand: used,
            ..Plan::default()
        };
        for file in &files {
            self.no_draft(file)?;
            plan.gone.push(file.clone());
            let drawn = layout_file(file)?;
            if self.text(&drawn)?.is_some() && !plan.gone.contains(&drawn) {
                plan.gone.push(drawn);
            }
        }
        self.carry_out(change, &plan)
    }

    pub(super) fn copy_to(&self, change: &Change) -> Result<Value, BlokError> {
        let file = editable(&change.file)?;
        let to = editable(change.to.as_deref().unwrap_or_default())?;
        if self.root.join(to).exists() || self.draft_of(to)?.is_some() {
            return Err(conflict("file_exists", format!("{to} is already there.")));
        }
        let Some(text) = self.text(file)? else {
            let why = format!("There is no {file}.");
            return Err(refuse("file_not_found", ErrorCategory::NotFound, why));
        };
        let text = moved(&text, file, to, &BTreeMap::new()).unwrap_or(text);
        let changes = json!([{ "file": to, "action": "draft" }]);
        if change.dry_run {
            return Ok(json!({ "done": false, "changes": changes }));
        }
        let draft = Draft {
            base: None,
            text,
            saved_at_ms: chrono::Utc::now().timestamp_millis(),
            queries: BTreeMap::new(),
        };
        let raw = serde_json::to_string(&draft)
            .map_err(|e| BlokError::unexpected(e.to_string(), NODE))?;
        self.put(&format!("{}/{to}", super::DRAFTS), &raw)?;
        Ok(json!({ "done": true, "changes": changes, "opened": self.show(to)? }))
    }

    /// Writes the plan whole, or puts back what it changed.
    fn carry_out(&self, change: &Change, plan: &Plan) -> Result<Value, BlokError> {
        let known = |file: &String| self.root.join(file).exists();
        let written = plan.writes.keys().map(|file| {
            let action = if known(file) { "edit" } else { "create" };
            json!({ "file": file, "action": action })
        });
        let gone = plan.gone.iter();
        let gone = gone.map(|file| json!({ "file": file, "action": "delete" }));
        let changes: Vec<Value> = written.chain(gone).collect();
        let mut answer =
            json!({ "done": !change.dry_run, "changes": changes, "byHand": plan.by_hand });
        if change.dry_run {
            return Ok(answer);
        }
        let mut before = Vec::new();
        for file in plan.writes.keys().chain(&plan.gone) {
            before.push((file, self.text(file)?));
        }
        let trash = format!("{TRASH}/{}", chrono::Utc::now().timestamp_millis());
        if change.to.is_none() {
            for (file, text) in &before {
                self.put(
                    &format!("{trash}/{file}"),
                    text.as_deref().unwrap_or_default(),
                )?;
            }
            answer["trash"] = json!(trash);
        }
        if let Err(failed) = self.apply(plan) {
            for (file, text) in &before {
                let back = match text {
                    Some(text) => self.put(file, text),
                    None if !known(file) => Ok(()),
                    None => {
                        std::fs::remove_file(self.root.join(file)).map_err(|e| cli_io("undo", &e))
                    }
                };
                if let Err(e) = back {
                    eprintln!("blok: putting {file} back failed: {}", e.message);
                }
            }
            return Err(failed);
        }
        Ok(answer)
    }

    fn apply(&self, plan: &Plan) -> Result<(), BlokError> {
        // The old file first: with the new one beside it, two workflows would have one route.
        for file in &plan.gone {
            let path = crate::inside::guard(&self.root, file)?;
            std::fs::remove_file(&path).map_err(|e| cli_io(&format!("delete {file}"), &e))?;
        }
        for (file, text) in &plan.writes {
            self.put(file, text)?;
        }
        for file in &plan.gone {
            let mut folder = split(file).0;
            // Only a folder left empty goes.
            while folder.contains('/') && std::fs::remove_dir(self.root.join(folder)).is_ok() {
                folder = split(folder).0;
            }
        }
        Ok(())
    }
}

/// Whether `line` has `word` as a whole name.
fn names_it(line: &str, word: &str) -> bool {
    let part = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    line.match_indices(word).any(|(at, _)| {
        let (before, after) = (line.get(..at), line.get(at + word.len()..));
        let ends = word.ends_with('@') || !part(after.and_then(|a| a.chars().next()));
        ends && !part(before.and_then(|b| b.chars().next_back()))
    })
}

/// The text of the workflow (or test) `from` as the file `to`; `None` when nothing changes.
fn moved(text: &str, from: &str, to: &str, names: &BTreeMap<String, String>) -> Option<String> {
    let key = |file: &str| {
        let name = name_of(file);
        let name = name.strip_prefix("workflows/").unwrap_or(&name);
        name.trim_end_matches('@').to_owned()
    };
    let (old, new) = (key(from), key(to));
    let paths = rewrite(text, &|text| match text {
        Text::Value {
            key: "$schema" | "$ref",
            text,
        } => relative(text, from, to),
        Text::Key(text) | Text::Value { text, .. } => new_id(names, text),
    });
    let paths = paths.ok()?;
    let text = paths.as_deref().unwrap_or(text);
    let mut doc: Value = serde_json::from_str(text).ok()?;
    let name = doc.get("name").and_then(Value::as_str).unwrap_or_default();
    let name = if name == old {
        new
    } else if name == split(&old).1 {
        split(&new).1.to_owned()
    } else {
        return paths;
    };
    doc["name"] = json!(name);
    crate::json_merge::merge(text, &doc.to_string()).ok()
}
