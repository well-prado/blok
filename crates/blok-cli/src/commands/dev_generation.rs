//! What `blokctl dev` keeps of the engine it serves, so an edit of workflow files reloads only
//! them: the files are read again, those workflows and their callers are checked and sealed
//! again (`Engine::with_workflows`), and every other workflow keeps its checked shape and plan.
//! Anything else (a contract, a handler file added or removed, `schemas/`, `queries/`,
//! `templates/`, `blok.json`, `blok.lock`, the connections) still rebuilds the whole engine.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use blok_domain::{BlokError, ErrorCategory, NodeContract, Workflow, WorkflowShape};
use blok_engine::Engine;

use crate::connection_store::Connections;
use crate::project::WorkflowReader;

/// Files whose change makes the next reload a full one, though the watcher does not report them.
const SETTINGS: [&str; 3] = ["blok.json", "blok.lock", ".blok/connections.secret.json"];

/// One engine generation and what it was built from.
#[derive(Clone)]
pub(crate) struct Generation {
    pub engine: Arc<Engine>,
    pub workflows: Vec<(String, Workflow)>,
    pub shapes: BTreeMap<String, WorkflowShape>,
    pub contracts: Arc<Vec<NodeContract>>,
    /// Each workflow file with its workflow's id.
    pub files: BTreeMap<PathBuf, String>,
    pub reader: WorkflowReader,
    pub settings: Settings,
    /// Where its steps read their connections; a reload of workflows alone keeps them.
    pub connections: Option<Arc<Connections>>,
}

/// The contents of the [`SETTINGS`] files (`None`: missing).
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Settings(Vec<Option<Vec<u8>>>);

impl Settings {
    pub(crate) fn read(project_dir: &Path) -> Self {
        Self(
            SETTINGS
                .iter()
                .map(|file| std::fs::read(project_dir.join(file)).ok())
                .collect(),
        )
    }
}

/// A workflow file edited (or added), or removed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum WorkflowEdit {
    /// Sorted first, so a file renamed in the batch frees its id before the new one takes it.
    Removed(PathBuf),
    Written(PathBuf),
}

impl Generation {
    /// Whether `settings` (read now) are the ones this generation was built with.
    pub(crate) fn same_settings(&self, settings: &Settings) -> bool {
        self.settings == *settings
    }

    /// This generation after `edits`: the files read again, those workflows and their callers
    /// checked again on the same nodes. Fails as a full build would on a file that does not
    /// read, an id two files claim, or a check problem.
    pub(crate) fn edited(&self, edits: &[WorkflowEdit]) -> Result<Self, BlokError> {
        let mut next = self.clone();
        let mut changed = BTreeSet::new();
        let mut edits = edits.to_vec();
        edits.sort();
        for edit in &edits {
            next.apply(edit, &mut changed)?;
        }
        let (engine, shapes) = self
            .engine
            .with_workflows(next.workflows.clone(), &changed, &self.shapes)
            .map_err(|problems| {
                BlokError::new(
                    "workflow_check_failed",
                    problems.join("\n"),
                    "cli.engine",
                    ErrorCategory::Configuration,
                )
            })?;
        next.engine = Arc::new(engine);
        next.shapes = shapes;
        Ok(next)
    }

    /// Applies one edit to the workflows, in place (a workflow keeps its position), adding the
    /// ids it touched to `changed`.
    fn apply(
        &mut self,
        edit: &WorkflowEdit,
        changed: &mut BTreeSet<String>,
    ) -> Result<(), BlokError> {
        let (WorkflowEdit::Removed(path) | WorkflowEdit::Written(path)) = edit;
        let old = self.files.remove(path);
        let slot = old
            .as_ref()
            .and_then(|id| self.workflows.iter().position(|(w, _)| w == id));
        changed.extend(old);
        let read = match edit {
            WorkflowEdit::Removed(_) => None,
            WorkflowEdit::Written(_) => self.reader.read(path)?,
        };
        let Some((id, wf)) = read else {
            if let Some(i) = slot {
                self.workflows.remove(i);
            }
            return Ok(());
        };
        let taken = self.workflows.iter().enumerate();
        if taken
            .filter(|(i, _)| Some(*i) != slot)
            .any(|(_, (w, _))| *w == id)
        {
            let message = format!("{}: another workflow file is {id}", path.display());
            return Err(BlokError::invalid_input(message, "cli.project"));
        }
        changed.insert(id.clone());
        self.reader.add_workflow(&id);
        self.files.insert(path.clone(), id.clone());
        match slot {
            Some(i) => self.workflows[i] = (id, wf),
            None => self.workflows.push((id, wf)),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project::load_project_units;
    use blok_engine::EngineBuilder;

    fn write(path: &Path, route: &str, answer: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let doc = serde_json::json!({
            "name": "w", "version": "1.0.0",
            "trigger": { "http": { "method": "POST", "path": route } },
            "steps": [{ "name": "say", "node": "data/map@1", "inputs": { "answer": answer } }],
            "result": { "answer": "${say.answer}" }
        });
        std::fs::write(path, doc.to_string()).unwrap();
    }

    fn generation(dir: &Path) -> Generation {
        let loaded = load_project_units(dir).unwrap();
        let mut builder = EngineBuilder::new();
        for (id, wf) in &loaded.workflows {
            builder = builder.workflow(id.clone(), wf.clone());
        }
        let (engine, shapes) = builder.build().unwrap();
        Generation {
            engine: Arc::new(engine),
            workflows: loaded.workflows,
            shapes,
            contracts: Arc::default(),
            files: loaded.workflow_files,
            reader: loaded.workflow_reader,
            settings: Settings::read(dir),
            connections: None,
        }
    }

    fn ids(generation: &Generation) -> Vec<&str> {
        generation
            .workflows
            .iter()
            .map(|(id, _)| id.as_str())
            .collect()
    }

    fn route(generation: &Generation, id: &str) -> String {
        let wf = generation.engine.workflow(id).unwrap();
        let http = wf.trigger.as_ref().and_then(|t| t.http.as_ref()).unwrap();
        http.path.clone()
    }

    /// A project of `a`, `b` and `c` in a fresh folder named after `test`.
    fn project(test: &str) -> (PathBuf, [PathBuf; 3]) {
        let dir = std::env::temp_dir().join(format!("blok-dev-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let files = ["a", "b", "c"].map(|n| dir.join(format!("workflows/v1/{n}/{n}.json")));
        for (file, name) in files.iter().zip(["a", "b", "c"]) {
            write(file, &format!("/{name}"), name);
        }
        (dir, files)
    }

    #[test]
    fn edits_rename_and_remove_workflow_files_in_place() {
        let (dir, [a, b, _]) = project("generation-edit");
        let first = generation(&dir);
        let all = ["workflows/a@1", "workflows/b@1", "workflows/c@1"];
        assert_eq!(ids(&first), all);

        // An edit keeps the workflow where it was; the others keep their plans.
        write(&b, "/b-edited", "b2");
        let edited = first.edited(&[WorkflowEdit::Written(b)]).unwrap();
        assert_eq!(ids(&edited), all);
        assert_eq!(route(&edited, "workflows/b@1"), "/b-edited");
        let hash = |of: &Generation| of.reader.sources()["workflows/b@1"].hash.clone();
        assert_ne!(hash(&edited), hash(&first));
        for id in ["workflows/a@1", "workflows/c@1"] {
            assert_eq!(edited.engine.plan_hash(id), first.engine.plan_hash(id));
        }

        // A file renamed in one batch (the new name listed first) frees the old id.
        let moved = dir.join("workflows/v1/a2/a2.json");
        std::fs::create_dir_all(moved.parent().unwrap()).unwrap();
        std::fs::rename(&a, &moved).unwrap();
        let batch = [WorkflowEdit::Written(moved), WorkflowEdit::Removed(a)];
        let renamed = edited.edited(&batch).unwrap();
        let now = ["workflows/b@1", "workflows/c@1", "workflows/a2@1"];
        assert_eq!(ids(&renamed), now);
        assert!(renamed.engine.workflow("workflows/a@1").is_none());
        assert_eq!(route(&renamed, "workflows/a2@1"), "/a");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_taken_id_a_taken_route_or_new_settings_are_not_edited_in() {
        let (dir, [_, _, c]) = project("generation-refuse");
        let first = generation(&dir);

        // A second file with an id already taken is refused, as a full load refuses it.
        let twin = dir.join("workflows/b.json");
        write(&twin, "/twin", "twin");
        let err = first.edited(&[WorkflowEdit::Written(twin.clone())]);
        let err = err.err().unwrap();
        assert!(
            err.message
                .contains("another workflow file is workflows/b@1"),
            "{err:?}"
        );
        std::fs::remove_file(twin).unwrap();

        // A route two workflows answer fails the check.
        write(&c, "/b", "c2");
        let err = first.edited(&[WorkflowEdit::Written(c)]).err().unwrap();
        assert!(err.message.contains("both answer POST /b"), "{err:?}");

        // `blok.json` changed since the generation was built.
        assert!(first.same_settings(&Settings::read(&dir)));
        std::fs::write(dir.join("blok.json"), "{}").unwrap();
        assert!(!first.same_settings(&Settings::read(&dir)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
