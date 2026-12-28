//! A repository on GitLab, Bitbucket or Bitbucket Data Center (CLOUD-627). Its files are read and
//! written by Git's own protocol, the same on all of them; only its pull requests, its rules and
//! its tests are asked of the API each has.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{Seek, SeekFrom, Write};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory};
use blok_engine::SecretStore;
use tokio::sync::{Mutex, OnceCell};
use zip::write::SimpleFileOptions;

use super::bitbucket::Bitbucket;
use super::bitbucket_server::BitbucketServer;
use super::copy::{ALL_MOST, FILE_MOST, is_read};
use super::disk::Disk;
use super::gitlab::GitLab;
use super::host::{FileGap, Files, Gap, Host, Joined, Made, NewCommit, Pull, Tests, Tip};
use super::pack::{Kind, NewObject, Oid, Store};
use super::trees::{self, Changed, Entry, Trees};
use super::web::{Web, under};
use super::wire::{Part, Pushed, Wire};
use super::{Server, Where, branch_protected, refuse};

/// How far back two branches are followed to where they part, and how far when that is not enough.
const BACK: [u32; 2] = [1_000, 50_000];
/// Files whose changed lines are counted.
const COUNTED: usize = 200;
/// A longer text is a file somebody made with a program, and its lines are not counted.
const TEXT_COUNTED: usize = 512 * 1024;
/// The files after this long have no count: the server chose what they hold.
const COUNTING_MOST: Duration = Duration::from_secs(5);
/// Commits that are shown, the newest.
const SHOWN: usize = 1_000;
/// The rules of a branch seldom change, and publishing asks its server again.
const RULES_FOR: Duration = Duration::from_secs(30);

/// What each server's API is asked.
#[async_trait]
pub(super) trait Site: Send + Sync {
    /// Whether changes reach `branch` only by a pull request: also when the token may not know.
    async fn protected(&self, web: &Web, branch: &str) -> Result<bool, BlokError>;

    /// The pull requests from Studio's branch that are open, or that were joined, the newest first.
    async fn pulls(&self, web: &Web, open: bool) -> Result<Vec<Pull>, BlokError>;

    async fn joins(&self, web: &Web, pull: &Pull) -> Result<Option<bool>, BlokError>;

    async fn open_pull(&self, web: &Web, title: &str, body: &str) -> Result<Pull, BlokError>;

    async fn close_pull(&self, web: &Web, pull: &Pull) -> Result<(), BlokError>;

    async fn tests(&self, web: &Web, commit: &str) -> Result<Tests, BlokError>;
}

pub(super) struct Elsewhere {
    at: Arc<Where>,
    wire: Wire,
    site: Box<dyn Site>,
    /// Its Git was seen to do what this needs.
    speaks: OnceCell<()>,
    protected: Mutex<Option<(Instant, bool)>>,
}

fn oid(name: &str) -> Result<Oid, BlokError> {
    let why = "The repository named a commit that is none.";
    Oid::read(name).ok_or_else(|| refuse("git_away", ErrorCategory::Dependency, why.to_owned()))
}

/// Does `work` on what a server sent beside the requests of others (BLOK-722).
async fn beside<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, BlokError> + Send + 'static,
) -> Result<T, BlokError> {
    let done = tokio::task::spawn_blocking(work).await;
    done.map_err(|e| BlokError::unexpected(format!("{e}"), super::NODE))?
}

/// The folder of the commit `name`.
fn tree(store: &Store, name: Oid) -> Result<Oid, BlokError> {
    trees::commit(store, name).map(|one| one.tree)
}

/// What `store` has of a file, as text.
fn text_of(store: &Store, entry: Option<&Entry>) -> Option<String> {
    let entry = entry.filter(|entry| entry.is_plain())?;
    String::from_utf8(store.get(entry.name, Kind::Blob)?).ok()
}

/// A file that has the same text under another name was moved.
fn moved(changed: Vec<Changed>) -> Vec<(Changed, Option<String>)> {
    let mut gone: HashMap<Oid, Vec<String>> = HashMap::new();
    for one in changed.iter().filter(|one| one.after.is_none()) {
        if let Some(before) = &one.before {
            gone.entry(before.name).or_default().push(one.path.clone());
        }
    }
    let mut from: BTreeMap<String, String> = BTreeMap::new();
    for one in changed.iter().filter(|one| one.before.is_none()) {
        let old = one
            .after
            .as_ref()
            .and_then(|after| gone.get_mut(&after.name));
        if let Some(old) = old.and_then(Vec::pop) {
            from.insert(one.path.clone(), old);
        }
    }
    let took: HashSet<String> = from.values().cloned().collect();
    let stays = changed.into_iter().filter(|one| !took.contains(&one.path));
    stays
        .map(|one| {
            let old = from.remove(&one.path);
            (one, old)
        })
        .collect()
}

/// How many lines a change adds and takes away.
fn lines(before: Option<&str>, after: Option<&str>) -> (u64, u64) {
    let diff = crate::draft::diff::unified("file", before, after);
    let count = |mark: char| {
        diff.lines()
            .skip(2)
            .filter(|line| line.starts_with(mark))
            .count()
    };
    (count('+') as u64, count('-') as u64)
}

impl Elsewhere {
    pub(super) fn new(
        at: Arc<Where>,
        secrets: Arc<dyn SecretStore>,
        disk: Arc<Disk>,
    ) -> Result<Self, BlokError> {
        let site: Box<dyn Site> = match at.server {
            Server::Bitbucket => Box::new(Bitbucket(Arc::clone(&at))),
            Server::BitbucketServer => Box::new(BitbucketServer(Arc::clone(&at))),
            _ => Box::new(GitLab(Arc::clone(&at))),
        };
        let folder = if at.server == Server::BitbucketServer {
            "scm/"
        } else {
            ""
        };
        let wire = Wire {
            web: Web::new(&at, secrets)?,
            remote: under(&at.url, &format!("{folder}{}.git", at.repository), &[])?,
            disk,
        };
        Ok(Self {
            at,
            wire,
            site,
            speaks: OnceCell::new(),
            protected: Mutex::default(),
        })
    }

    async fn is_protected(&self) -> Result<bool, BlokError> {
        let mut known = self.protected.lock().await;
        if let Some((at, protected)) = *known
            && at.elapsed() < RULES_FOR
        {
            return Ok(protected);
        }
        let protected = self.site.protected(&self.wire.web, &self.at.base).await?;
        *known = Some((Instant::now(), protected));
        Ok(protected)
    }

    /// The files between two commits, with how many lines each changed.
    async fn files(&self, from: Oid, to: Oid) -> Result<Vec<FileGap>, BlokError> {
        let store = self.wire.fetch(&[from, to], Part::Trees).await?;
        let changed = beside(move || {
            let (from, to) = (tree(&store, from)?, tree(&store, to)?);
            Trees::new(&store).changed(from, to).map(moved)
        });
        let changed = changed.await?;
        let both = changed.iter().take(COUNTED);
        let both = both
            .flat_map(|(one, _)| [&one.before, &one.after])
            .flatten();
        let mut wants: Vec<Oid> = both
            .filter(|one| one.is_plain())
            .map(|one| one.name)
            .collect();
        wants.sort_unstable();
        wants.dedup();
        let texts = self.wire.fetch(&wants, Part::Objects).await?;
        beside(move || Ok(Self::counted(changed, &texts))).await
    }

    fn counted(changed: Vec<(Changed, Option<String>)>, texts: &Store) -> Vec<FileGap> {
        let until = Instant::now() + COUNTING_MOST;
        let shown = |(at, (one, from)): (usize, (Changed, Option<String>))| {
            let action = match (&one.before, &one.after) {
                _ if from.is_some() => "move",
                (None, _) => "create",
                (_, None) => "delete",
                _ => "edit",
            };
            let count = || {
                let text = |entry: &Option<Entry>| text_of(texts, entry.as_ref());
                let (before, after) = (text(&one.before), text(&one.after));
                let long = |text: &Option<String>| {
                    text.as_ref().is_some_and(|text| text.len() > TEXT_COUNTED)
                };
                let counts = !long(&before) && !long(&after);
                counts.then(|| lines(before.as_deref(), after.as_deref()))
            };
            let counts = at < COUNTED && from.is_none() && Instant::now() < until;
            let count = counts.then(count).flatten();
            let count = count.or_else(|| from.is_some().then_some((0, 0)));
            FileGap {
                path: one.path,
                from,
                action,
                added: count.map(|(added, _)| added),
                removed: count.map(|(_, removed)| removed),
            }
        };
        changed.into_iter().enumerate().map(shown).collect()
    }

    /// Sends a commit of `tree` and moves `branch` there from `old`; `None` when it was no longer
    /// where it was, or why the server refused.
    async fn push(
        &self,
        branch: &str,
        old: Option<&str>,
        commit: NewObject,
        mut objects: Vec<NewObject>,
    ) -> Result<Result<Oid, Option<String>>, BlokError> {
        let name = commit.name;
        objects.push(commit);
        let Pushed::Refused(why) = self.wire.push(branch, old, name, &objects).await? else {
            return Ok(Ok(name));
        };
        let now = self.wire.tips(&[branch]).await?.pop().flatten();
        Ok(Err((now.as_deref() == old).then_some(why)))
    }

    /// The commit both sides of `theirs` make joined into `ours`.
    async fn joined(
        &self,
        ours: &str,
        theirs: &str,
        who: &str,
        message: &str,
    ) -> Result<Option<(NewObject, Vec<NewObject>)>, BlokError> {
        let (our, their) = (oid(ours)?, oid(theirs)?);
        let known = self.history(our, their).await?;
        let from = trees::apart(&known, our, their)
            .ok_or_else(|| self.apart())?
            .from;
        let store = self.wire.fetch(&[from, our, their], Part::Trees).await?;
        let made = beside(move || {
            let mut all = Trees::new(&store);
            let trees = (
                tree(&store, from)?,
                tree(&store, our)?,
                tree(&store, their)?,
            );
            let made = all.joined(trees.0, trees.1, trees.2)?;
            Ok(made.ok().map(|made| (made, all.made)))
        });
        let Some((made, objects)) = made.await? else {
            return Ok(None);
        };
        let now = chrono::Utc::now().timestamp();
        let commit = trees::new_commit(made, &[our, their], (who, now), message);
        Ok(Some((commit, objects)))
    }

    fn apart(&self) -> BlokError {
        let why = format!(
            "The branches {} and {} have no commit in common. Take {} away from the repository to start again.",
            self.at.base, self.at.branch, self.at.branch
        );
        refuse("git_apart", ErrorCategory::Conflict, why)
    }

    /// As much of the history of both as it takes to see where they part.
    async fn history(
        &self,
        base: Oid,
        studio: Oid,
    ) -> Result<HashMap<Oid, trees::Commit>, BlokError> {
        let mut known = HashMap::new();
        for back in BACK {
            let store = self
                .wire
                .fetch(&[base, studio], Part::History(back))
                .await?;
            known = beside(move || Ok(trees::history(&store))).await?;
            if trees::apart(&known, base, studio).is_some() {
                break;
            }
        }
        Ok(known)
    }

    /// The files Studio reads, as GitHub zips them.
    fn zipped(
        folder: &str,
        files: &[(String, Entry)],
        store: &Store,
    ) -> std::io::Result<std::fs::File> {
        let mut zip = zip::ZipWriter::new(tempfile::tempfile()?);
        // The same file may be there under many names: what is over is refused once it is opened.
        let mut left = ALL_MOST;
        for (path, entry) in files {
            let options = SimpleFileOptions::default();
            let path = match folder {
                "" => format!("repository/{path}"),
                folder => format!("repository/{folder}/{path}"),
            };
            // What is no text, or too large to have come, is there all the same: Studio says so.
            let body = entry.is_plain().then(|| store.get(entry.name, Kind::Blob));
            let body = body.flatten().filter(|body| body.len() as u64 <= FILE_MOST);
            let body = body.unwrap_or_else(|| vec![0xff]);
            zip.start_file(path, options)?;
            zip.write_all(&body)?;
            let Some(less) = left.checked_sub(body.len() as u64) else {
                break;
            };
            left = less;
        }
        let mut file = zip.finish()?;
        file.seek(SeekFrom::Start(0))?;
        Ok(file)
    }
}

/// Whether a server's words are of a rule that keeps changes out of a branch.
fn is_a_rule(why: &str) -> bool {
    let why = why.to_lowercase();
    [
        "protected branch",
        "read-only",
        "pull request",
        "not allowed to push",
        "permission denied to update",
    ]
    .iter()
    .any(|words| why.contains(words))
}

#[async_trait]
impl Host for Elsewhere {
    async fn tips(&self) -> Result<(Option<Tip>, Option<Tip>), BlokError> {
        self.speaks.get_or_try_init(|| self.wire.speaks()).await?;
        let mut tips = self.wire.tips(&[&self.at.base, &self.at.branch]).await?;
        let studio = tips.pop().flatten();
        let Some(base) = tips.pop().flatten() else {
            return Ok((None, None));
        };
        let tip = |commit, protected| Tip {
            commit,
            tree: String::new(),
            protected,
        };
        let base = tip(base, self.is_protected().await?);
        Ok((Some(base), studio.map(|commit| tip(commit, false))))
    }

    async fn gap(&self, base: &Tip, studio: &Tip) -> Result<Option<Gap>, BlokError> {
        let (main, ours) = (oid(&base.commit)?, oid(&studio.commit)?);
        let known = self.history(main, ours).await?;
        let apart = trees::apart(&known, main, ours).ok_or_else(|| self.apart())?;
        if apart.ahead.is_empty() {
            return Ok(None);
        }
        let shown = apart.ahead.len().saturating_sub(SHOWN);
        let commits = apart.ahead.iter().skip(shown).map(|one| {
            let at = Some(one.at.saturating_mul(1000));
            Made::new(one.name.to_string(), &one.title, &one.by, at)
        });
        let joined = self.site.pulls(&self.wire.web, false).await?;
        Ok(Some(Gap {
            behind: apart.from != main,
            from: apart.from.to_string(),
            files: self.files(apart.from, ours).await?,
            commits: commits.collect(),
            merged: joined.iter().any(|pull| pull.is_at(&studio.commit)),
        }))
    }

    async fn zip(&self, commit: &str) -> Result<std::fs::File, BlokError> {
        let store = self
            .wire
            .fetch_in_room(&[oid(commit)?], Part::Trees)
            .await?;
        let (name, folder) = (oid(commit)?, self.at.folder.clone());
        let files = beside(move || {
            let mut trees = Trees::new(&store);
            let project = trees.find(tree(&store, name)?, &folder)?;
            match project.filter(Entry::is_folder) {
                Some(project) => trees.files(project.name, &|path| is_read(path) || leads(path)),
                None => Ok(Vec::new()),
            }
        });
        let files = files.await?;
        let plain = files.iter().filter(|(_, entry)| entry.is_plain());
        let mut wants: Vec<Oid> = plain.map(|(_, entry)| entry.name).collect();
        wants.sort_unstable();
        wants.dedup();
        let store = self.wire.fetch_in_room(&wants, Part::Objects).await?;
        let folder = self.at.folder.clone();
        let zipped = move || {
            let zipped = Self::zipped(&folder, &files, &store);
            zipped.map_err(|e| crate::project::cli_io("keep the repository's files", &e))
        };
        beside(zipped).await
    }

    async fn text(&self, path: &str, commit: &str) -> Result<Option<String>, BlokError> {
        let (name, path) = (oid(commit)?, path.to_owned());
        let store = self.wire.fetch(&[name], Part::Trees).await?;
        let entry = beside(move || Trees::new(&store).find(tree(&store, name)?, &path));
        let Some(entry) = entry.await?.filter(Entry::is_plain) else {
            return Ok(None);
        };
        let store = self.wire.fetch(&[entry.name], Part::Objects).await?;
        let text = text_of(&store, Some(&entry));
        text.map(Some)
            .ok_or_else(|| self.wire.web.strange("a text"))
    }

    async fn commit(&self, new: &NewCommit<'_>) -> Result<Option<String>, BlokError> {
        let over = match &new.files {
            Files::Of(tip) | Files::Over(tip, _) => &tip.commit,
        };
        let over = oid(over)?;
        let store = self.wire.fetch(&[over], Part::Trees).await?;
        let mut root = tree(&store, over)?;
        let mut objects = Vec::new();
        if let Files::Over(_, changed) = &new.files {
            let mut names = BTreeMap::new();
            for (path, text) in changed {
                let blob = text
                    .as_ref()
                    .map(|text| NewObject::new(Kind::Blob, text.clone().into_bytes()));
                names.insert(path.clone(), blob.as_ref().map(|blob| blob.name));
                objects.extend(blob);
            }
            let made = beside(move || {
                let mut all = Trees::new(&store);
                Ok((all.with(root, &names)?, all.made))
            });
            let made = made.await?;
            root = made.0;
            objects.extend(made.1);
        }
        let parents = new.parents.iter().map(|parent| oid(parent));
        let parents: Vec<Oid> = parents.collect::<Result<_, _>>()?;
        let now = chrono::Utc::now().timestamp();
        let commit = trees::new_commit(root, &parents, (new.who, now), new.message);
        match self.push(&self.at.branch, new.end, commit, objects).await? {
            Ok(made) => Ok(Some(made.to_string())),
            Err(None) => Ok(None),
            Err(Some(why)) if is_a_rule(&why) => Err(branch_protected(&self.at)),
            Err(Some(why)) => Err(self.wire.web.refused("take the commit", &why)),
        }
    }

    async fn catch_up(&self, base: &str, studio: &str, message: &str) -> Result<bool, BlokError> {
        let made = self.joined(studio, base, "Studio", message).await?;
        let Some((commit, objects)) = made else {
            return Ok(false);
        };
        let pushed = self.push(&self.at.branch, Some(studio), commit, objects);
        // Somebody else's commit came first: what comes next is looked at again.
        Ok(pushed.await?.is_ok())
    }

    async fn join(
        &self,
        base: &str,
        head: &str,
        (who, message): (&str, &str),
    ) -> Result<Joined, BlokError> {
        *self.protected.lock().await = None;
        if self.is_protected().await? {
            return Ok(Joined::Protected);
        }
        let Some((commit, objects)) = self.joined(base, head, who, message).await? else {
            return Ok(Joined::Conflict);
        };
        match self
            .push(&self.at.base, Some(base), commit, objects)
            .await?
        {
            Ok(made) => Ok(Joined::Done(Some(made.to_string()), None)),
            Err(None) => {
                let why = format!("{} moved while you published. Publish again.", self.at.base);
                Err(refuse("busy", ErrorCategory::Conflict, why))
            }
            Err(Some(why)) if is_a_rule(&why) => Ok(Joined::Protected),
            Err(Some(why)) => Err(self.wire.web.refused("join the branches", &why)),
        }
    }

    async fn open_pulls(&self) -> Result<Vec<Pull>, BlokError> {
        self.site.pulls(&self.wire.web, true).await
    }

    async fn joins(&self, pull: &Pull) -> Result<Option<bool>, BlokError> {
        self.site.joins(&self.wire.web, pull).await
    }

    async fn open_pull(&self, title: &str, body: &str) -> Result<Pull, BlokError> {
        self.site.open_pull(&self.wire.web, title, body).await
    }

    async fn close_pull(&self, pull: &Pull) -> Result<(), BlokError> {
        self.site.close_pull(&self.wire.web, pull).await
    }

    async fn tests(&self, commit: &str) -> Result<Tests, BlokError> {
        self.site.tests(&self.wire.web, commit).await
    }
}

/// Whether a folder of the project, with a `/` at its end, is on the way to what Studio reads.
fn leads(folder: &str) -> bool {
    let read = ["workflows/", "queries/", "nodes/", "studio/layout/"];
    let near = |read: &&str| read.starts_with(folder) || folder.starts_with(*read);
    folder.ends_with('/') && read.iter().any(near)
}
