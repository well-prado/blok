//! The repository's files as Studio's routes ask for them. They call from a thread that may wait.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::path::Path;
use std::sync::Arc;

use blok_domain::{BlokError, ErrorCategory};
use blok_server::studio_api::files::{Action, Change, ProjectFiles, QueryText, Written};
use blok_server::studio_api::shelf::{Draft, Facts, Offers, Shelf};
use serde_json::Value;

use super::{Act, Git, refuse};
use crate::commands::migrate::checksum;
use crate::commands::studio_files::instance_of;
use crate::commands::studio_shelf::draft_in;

pub(crate) struct GitFiles {
    git: Arc<Git>,
    who: String,
}

impl GitFiles {
    pub(crate) fn new(git: Arc<Git>) -> Self {
        Self {
            git,
            who: "Studio".to_owned(),
        }
    }

    /// Only for what waits in the database.
    fn aside(&self) -> Act<'_> {
        Act {
            who: &self.who,
            commit: None,
        }
    }

    fn commit(&self, message: String) -> Act<'_> {
        Act {
            who: &self.who,
            commit: Some(message),
        }
    }
}

fn wait<T>(work: impl Future<Output = T>) -> T {
    tokio::runtime::Handle::current().block_on(work)
}

impl ProjectFiles for GitFiles {
    fn acting(&self, who: &str) -> Option<Arc<dyn ProjectFiles>> {
        Some(Arc::new(Self {
            git: Arc::clone(&self.git),
            who: who.to_owned(),
        }))
    }

    fn stays_here(&self) -> bool {
        false
    }

    fn queries(&self) -> Result<Option<BTreeMap<String, QueryText>>, BlokError> {
        let read = |copy: &super::copy::Copy| crate::project::load_queries(copy.path());
        let saved = wait(self.git.read(read))?.into_iter();
        let with_base = |(name, text): (String, String)| {
            let base = Some(checksum(&text));
            (name, QueryText { text, base })
        };
        Ok(Some(saved.map(with_base).collect()))
    }

    /// Who may write was settled at the door: this Studio is always behind its keys.
    fn allows(&self, _key: &str) -> bool {
        true
    }

    fn instance(&self) -> String {
        instance_of(&format!(
            "{}#{}",
            self.git.at.repository, self.git.at.branch
        ))
    }

    fn ticket(&self) -> Result<String, BlokError> {
        let why = "This Studio opens with a key: blokctl studio keys add.".to_owned();
        Err(refuse("read_only", ErrorCategory::Configuration, why))
    }

    fn redeem(&self, _ticket: &str) -> Option<String> {
        None
    }

    fn open(&self, file: &str) -> Result<Value, BlokError> {
        wait(self.git.read(|copy| copy.files.open(file)))
    }

    fn save(&self, file: &str, written: &Written) -> Result<Value, BlokError> {
        let verb = if written.base.is_some() {
            "Edit"
        } else {
            "Add"
        };
        let act = self.commit(format!("{verb} {file}"));
        wait(self.git.act(act, |files| files.save(file, written)))
    }

    fn case(&self, file: &str, name: &str) -> Result<Value, BlokError> {
        wait(self.git.read(|copy| copy.files.case(file, name)))
    }

    fn add_case(&self, file: &str, case: &Value) -> Result<Value, BlokError> {
        let act = self.commit(format!("Add a test case of {file}"));
        wait(self.git.act(act, |files| files.add_case(file, case)))
    }

    fn drafts(&self) -> Result<Vec<Value>, BlokError> {
        wait(self.git.read(|copy| copy.files.drafts()))
    }

    fn keep_draft(&self, file: &str, written: &Written) -> Result<Value, BlokError> {
        let work = |files: &_| ProjectFiles::keep_draft(files, file, written);
        wait(self.git.act(self.aside(), work))
    }

    fn drop_draft(&self, file: &str, draft: &str) -> Result<Value, BlokError> {
        let work = |files: &_| ProjectFiles::drop_draft(files, file, draft);
        wait(self.git.act(self.aside(), work))
    }

    fn change(&self, change: &Change) -> Result<Value, BlokError> {
        let (file, to) = (&change.file, change.to.as_deref().unwrap_or_default());
        let act = match change.action {
            Action::Move => self.commit(format!("Move {file} to {to}")),
            Action::Delete => self.commit(format!("Delete {file}")),
            // The draft of a new one.
            Action::Copy => self.aside(),
        };
        let work = |files: &crate::commands::studio_files::Files| {
            let mut answer = files.change(change)?;
            // What was deleted is in the history of the repository.
            if let Some(trash) = answer.as_object_mut().and_then(|a| a.remove("trash"))
                && let Some(trash) = trash.as_str()
            {
                files.empty(Path::new(trash))?;
            }
            Ok(answer)
        };
        wait(self.git.act(act, work))
    }

    fn layout(&self, file: &str) -> Result<Value, BlokError> {
        wait(self.git.read(|copy| copy.files.layout(file)))
    }

    /// Goes in the next commit: a block that is dragged is not one of its own.
    fn set_layout(&self, file: &str, layout: &Value) -> Result<Value, BlokError> {
        let work = |files: &_| ProjectFiles::set_layout(files, file, layout);
        wait(self.git.act(self.aside(), work))
    }
}

/// What a Studio with no project's folder knows of the project: how it reads a workflow, by the
/// `blok.json` of its repository.
pub(crate) struct GitShelf(pub(crate) Arc<Git>);

impl Shelf for GitShelf {
    fn connected(&self) -> Option<BTreeSet<String>> {
        None
    }

    fn offers(&self) -> Offers {
        Offers::default()
    }

    fn facts(&self, _id: &str) -> Facts {
        Facts::default()
    }

    fn draft(&self, file: &str, text: &str, nodes: &[String]) -> Result<Draft, BlokError> {
        let read = |copy: &super::copy::Copy| draft_in(copy.path(), file, text, nodes);
        wait(self.0.read(read))
    }
}
