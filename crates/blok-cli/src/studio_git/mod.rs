//! A Studio on a server writes the project's workflows in its repository (BLOK-458), never in the
//! app: `blok.json` `"studio": { "git": { "repository": "owner/name" } }`, for `blokctl studio
//! serve`. Each save is a commit on a branch of Studio's own, `blok-studio/<branch>`, made over the
//! commit the person saw; where somebody else came first it is made again over theirs, so nobody
//! erases what another saved. Drafts and drawings wait in the app's database.

mod copy;
mod disk;
mod files;
mod github;
mod publish;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use blok_domain::{BlokError, ErrorCategory};
use blok_engine::{MetadataRecord, SecretStore, StudioMetadataStore};
use blok_server::studio_api::gate::{GitToken, GrantedGit};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::sync::{Mutex, OwnedSemaphorePermit};

use self::copy::Copy;
use self::disk::Blocks;
use self::github::{GitHub, NewCommit, Tip};
use crate::commands::studio_files::{DRAFTS, Files, LAYOUT};
use crate::project::{StudioGit, StudioPublish};

pub(crate) use self::disk::Disk;
pub(crate) use self::files::{GitFiles, GitShelf};

const NODE: &str = "studio.git";
const API: &str = "https://api.github.com";
const CONNECTION: &str = "studio-git";
/// Where drafts and drawings wait: this process may be started again at any time.
const DRAFTS_KEPT: &str = "studio-drafts";
const DRAWINGS_KEPT: &str = "studio-drawings";
/// What is shown may be this old; what is saved is always over the newest commit.
const FRESH: Duration = Duration::from_secs(15);
/// How often a save that found somebody else's commit is made again.
const TRIES: usize = 4;
/// About what a project with a repository keeps in memory while it is open, in bytes: the names of
/// its files, what waits to be published and the connections to GitHub.
pub(crate) const TAKES: u64 = 8 * 1024 * 1024;
/// The text of the drafts of a project, or of its drawings, that wait in the database.
const KEPT_MOST: usize = 16 * 1024 * 1024;
/// The same on disk, where a short one takes a block and its folders one each.
const KEPT_ON_DISK: u64 = 32 * 1024 * 1024;
/// What a copy may grow on disk before it is made again.
const GROWS: u64 = 16 * 1024 * 1024;
/// What it takes to open a project: the archive, the copy, and what waits in the database.
const OPENING: u64 = github::ZIP_MOST + copy::DISK_MOST + 2 * KEPT_ON_DISK + GROWS;

fn refuse(code: &str, category: ErrorCategory, why: String) -> BlokError {
    BlokError::new(code, why, NODE, category)
}

fn drafts_too_large(most: &str) -> BlokError {
    let why = format!(
        "The drafts of this project are over {most}. Drop some of them from the app's database."
    );
    refuse("drafts_too_large", ErrorCategory::Validation, why)
}

/// Where the project is.
struct Where {
    /// `owner/name`.
    repository: String,
    /// The branch that is deployed.
    base: String,
    /// The branch Studio commits to.
    branch: String,
    /// The project's folder in the repository, or nothing.
    folder: String,
    /// The connection its token is in.
    connection: String,
    /// Where a person finds that token: `the connection "studio-git"`.
    kept_in: String,
    api: String,
    publish: Option<StudioPublish>,
}

impl Where {
    fn read(git: &StudioGit) -> Result<Self, BlokError> {
        let bad = |why: String| {
            let why = format!("blok.json \"studio\": {{ \"git\" }}: {why}");
            refuse("invalid_studio_git", ErrorCategory::Configuration, why)
        };
        let names: Vec<&str> = git.repository.split('/').collect();
        if names.len() != 2 || !names.iter().all(|name| is_name(name)) {
            return Err(bad(format!(
                "\"repository\" is \"owner/name\" on GitHub, not \"{}\".",
                git.repository
            )));
        }
        let base = git.branch.clone().unwrap_or_else(|| "main".to_owned());
        if !base.split('/').all(is_name) {
            return Err(bad(format!("\"{base}\" is not a branch's name.")));
        }
        let folder = git.folder.as_deref().unwrap_or_default();
        let folder = folder.trim_start_matches("./").trim_matches('/');
        if !folder.is_empty() && !folder.split('/').all(is_name) {
            return Err(bad(format!(
                "\"folder\" is a folder of the repository, such as services/api, not \"{folder}\"."
            )));
        }
        let api = git.api.clone().unwrap_or_else(|| API.to_owned());
        if !carries_a_token(&api) {
            return Err(bad(format!("\"api\" is an https address, not \"{api}\".")));
        }
        let connection = git.connection.clone();
        let connection = connection.unwrap_or_else(|| CONNECTION.to_owned());
        Ok(Self {
            repository: git.repository.clone(),
            branch: format!("blok-studio/{base}"),
            base,
            folder: folder.to_owned(),
            kept_in: format!("the connection \"{connection}\""),
            connection,
            api,
            publish: git.publish,
        })
    }

    /// `file` of the project, from the top of the repository.
    fn in_repository(&self, file: &str) -> String {
        match self.folder.as_str() {
            "" => file.to_owned(),
            folder => format!("{folder}/{file}"),
        }
    }

    /// A path of the repository in the project; `None` for one outside it.
    fn in_project<'a>(&self, path: &'a str) -> Option<&'a str> {
        match self.folder.as_str() {
            "" => Some(path),
            folder => path.strip_prefix(folder)?.strip_prefix('/'),
        }
    }
}

/// A part of a path or of a branch's name.
fn is_name(part: &str) -> bool {
    let fine = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ' ' | '+' | '@');
    !part.is_empty() && part != "." && part != ".." && part.chars().all(fine)
}

/// The token goes there: over https, or to this machine.
fn carries_a_token(api: &str) -> bool {
    let Ok(url) = reqwest::Url::parse(api) else {
        return false;
    };
    let here = matches!(url.host_str(), Some("127.0.0.1" | "localhost"));
    url.scheme() == "https" || (url.scheme() == "http" && here)
}

/// Where the two branches are.
#[derive(Clone)]
struct Stand {
    base: Tip,
    studio: Option<Tip>,
    /// What Studio's branch has that the other does not.
    gap: Option<Gap>,
}

#[derive(Clone)]
struct Gap {
    behind: bool,
    /// The commit both come from.
    from: String,
    files: Vec<Value>,
    commits: Vec<Value>,
    /// Its pull request was joined, as one commit or several.
    merged: bool,
}

impl Stand {
    /// What waits to be published, on Studio's branch.
    fn waiting(&self) -> Option<(&Tip, &Gap)> {
        let gap = self.gap.as_ref()?;
        (!gap.merged && !gap.files.is_empty()).then_some((self.studio.as_ref()?, gap))
    }

    /// The commit the project is read from.
    fn head(&self) -> &Tip {
        self.waiting().map_or(&self.base, |(tip, _)| tip)
    }

    /// The parents of the next commit. A branch that was published goes on from the other one, and
    /// is never forced back.
    fn parents(&self) -> Vec<&str> {
        let base = self.base.commit.as_str();
        match (&self.studio, self.waiting()) {
            (_, Some((tip, _))) => vec![&tip.commit],
            (Some(old), None) if self.gap.is_some() => vec![base, &old.commit],
            _ => vec![base],
        }
    }
}

#[derive(Default)]
struct State {
    stand: Option<(Instant, Stand)>,
    /// The project as a commit has it.
    copy: Option<Held>,
    /// What `GET /publish` said last: a screen that is open asks often.
    waiting: Option<(Instant, Value)>,
}

struct Held {
    commit: String,
    copy: Copy,
    used: Instant,
    room: OwnedSemaphorePermit,
}

impl Held {
    /// Whether the copy and what waits still fit in the room they have on disk.
    fn fits(&self, kept: &Kept) -> bool {
        let room = self.room.num_permits() as u64 * 1024 * 1024;
        self.copy.takes + kept.on_disk() <= room
    }
}

impl State {
    fn forget(&mut self) {
        self.stand = None;
        self.waiting = None;
    }
}

pub(crate) struct Git {
    github: GitHub,
    at: Arc<Where>,
    kept: Arc<dyn StudioMetadataStore>,
    state: Arc<Mutex<State>>,
    disk: Arc<Disk>,
}

/// What waited in the database when a change began.
struct Kept {
    drafts: BTreeMap<String, String>,
    drawings: BTreeMap<String, String>,
}

impl Kept {
    fn on_disk(&self) -> u64 {
        Blocks::of(&self.drafts) + Blocks::of(&self.drawings)
    }
}

/// A change somebody makes.
struct Act<'a> {
    who: &'a str,
    /// What the commit says; `None` for what only waits in the database.
    commit: Option<String>,
    /// The file or folder it is about.
    on: &'a str,
}

impl Git {
    pub(crate) fn open(
        git: &StudioGit,
        secrets: Arc<dyn SecretStore>,
        kept: Arc<dyn StudioMetadataStore>,
    ) -> Result<Self, BlokError> {
        Self::at(Where::read(git)?, secrets, kept, Arc::new(Disk::new(None)))
    }

    /// The repository a panel gave with a ticket, and its newest token (CLOUD-513).
    pub(crate) fn granted(
        git: &GrantedGit,
        token: Arc<GitToken>,
        kept: Arc<dyn StudioMetadataStore>,
        disk: Arc<Disk>,
    ) -> Result<Self, BlokError> {
        let publish = git.publish.as_deref().map(|how| match how {
            "merge" => StudioPublish::Merge,
            _ => StudioPublish::PullRequest,
        });
        let mut at = Where::read(&StudioGit {
            repository: git.repository.clone(),
            branch: Some(git.branch.clone()),
            folder: git.folder.clone(),
            publish,
            connection: None,
            api: git.api.clone(),
        })?;
        "the panel".clone_into(&mut at.kept_in);
        Self::at(at, Arc::new(FromPanel(token)), kept, disk)
    }

    fn at(
        at: Where,
        secrets: Arc<dyn SecretStore>,
        kept: Arc<dyn StudioMetadataStore>,
        disk: Arc<Disk>,
    ) -> Result<Self, BlokError> {
        let at = Arc::new(at);
        let state = Arc::default();
        disk.knows(&state);
        Ok(Self {
            github: GitHub::new(Arc::clone(&at), secrets)?,
            at,
            kept,
            state,
            disk,
        })
    }

    /// Where the branches are, asked again when what is known is old or `now` is needed.
    async fn stand(&self, state: &mut State, now: bool) -> Result<Stand, BlokError> {
        let known = state.stand.as_ref();
        if let Some((_, stand)) = known.filter(|(at, _)| !now && at.elapsed() < FRESH) {
            return Ok(stand.clone());
        }
        let base = self.github.tip(&self.at.base).await?.ok_or_else(|| {
            let (branch, repository) = (&self.at.base, &self.at.repository);
            let why = format!(
                "{repository} has no branch \"{branch}\", or the token of {} may not see it.",
                self.at.kept_in
            );
            refuse("git_not_found", ErrorCategory::Configuration, why)
        })?;
        let studio = self.github.tip(&self.at.branch).await?;
        let same = |stand: &&Stand| {
            let tip = |tip: &Option<Tip>| tip.as_ref().map(|tip| tip.commit.clone());
            stand.base.commit == base.commit && tip(&stand.studio) == tip(&studio)
        };
        let gap = match (known.map(|(_, stand)| stand).filter(same), &studio) {
            (Some(stand), _) => stand.gap.clone(),
            (None, Some(tip)) => self.gap(&base, tip).await?,
            (None, None) => None,
        };
        let stand = Stand { base, studio, gap };
        state.stand = Some((Instant::now(), stand.clone()));
        Ok(stand)
    }

    async fn gap(&self, base: &Tip, studio: &Tip) -> Result<Option<Gap>, BlokError> {
        let path = format!("compare/{}...{}", base.commit, studio.commit);
        let mut found = self.github.get(&path, &[], "compare two branches").await?;
        if found["ahead_by"].as_u64().unwrap_or_default() == 0 {
            return Ok(None);
        }
        let from = github::sha(&found["merge_base_commit"])?;
        let mut list = |name: &str| match found[name].take() {
            Value::Array(list) => list,
            _ => Vec::new(),
        };
        let files = list("files").iter().map(file_shown).collect();
        let commits = list("commits").iter().map(commit_shown).collect();
        let closed = self.pulls("closed").await?;
        let merged = closed.iter().any(|pull| {
            pull["head"]["sha"] == studio.commit.as_str() && !pull["merged_at"].is_null()
        });
        Ok(Some(Gap {
            behind: found["behind_by"].as_u64().unwrap_or_default() > 0,
            from,
            files,
            commits,
            merged,
        }))
    }

    /// The pull requests from Studio's branch, the newest first.
    async fn pulls(&self, state: &str) -> Result<Vec<Value>, BlokError> {
        let owner = self.at.repository.split('/').next().unwrap_or_default();
        let head = format!("{owner}:{}", self.at.branch);
        let query = [
            ("head", head.as_str()),
            ("base", self.at.base.as_str()),
            ("state", state),
            ("sort", "updated"),
            ("direction", "desc"),
            ("per_page", "10"),
        ];
        let what = "list the pull requests";
        match self.github.get("pulls", &query, what).await? {
            Value::Array(list) => Ok(list),
            _ => Err(github::strange("a list")),
        }
    }

    /// The project as `stand` has it, with the drafts and drawings that wait.
    async fn copy<'a>(
        &self,
        state: &'a mut State,
        stand: &Stand,
    ) -> Result<(&'a mut Copy, Kept), BlokError> {
        let head = &stand.head().commit;
        let known = state.copy.take().filter(|one| &one.commit == head);
        let kept = Kept {
            drafts: self.kept(DRAFTS_KEPT).await?,
            drawings: self.kept(DRAWINGS_KEPT).await?,
        };
        let mut ready = match known.filter(|one| one.fits(&kept)) {
            Some(one) => one,
            None => self.fetch(head, &kept).await?,
        };
        lay(&ready.copy, &kept)?;
        ready.used = Instant::now();
        Ok((&mut state.copy.insert(ready).copy, kept))
    }

    async fn fetch(&self, head: &str, kept: &Kept) -> Result<Held, BlokError> {
        let mut room = self.disk.take(OPENING).await?;
        let copy = Copy::unpack(self.github.zip(head).await?, &self.at.folder)?;
        disk::keep_only(&mut room, copy.takes + kept.on_disk() + GROWS);
        Ok(Held {
            commit: head.to_owned(),
            copy,
            used: Instant::now(),
            room,
        })
    }

    async fn kept(&self, namespace: &str) -> Result<BTreeMap<String, String>, BlokError> {
        let all = self.kept.list(namespace).await?.into_iter();
        let mut left = KEPT_MOST;
        let text = |record: MetadataRecord| {
            let text = record.value["text"].as_str().map(str::to_owned);
            Some((record.key, text?))
        };
        let mut kept = BTreeMap::new();
        for (file, text) in all.filter_map(text) {
            let Some(rest) = left.checked_sub(text.len()) else {
                return Err(drafts_too_large("16 MB"));
            };
            left = rest;
            kept.insert(file, text);
        }
        if Blocks::of(&kept) > KEPT_ON_DISK {
            return Err(drafts_too_large("32 MB on disk"));
        }
        Ok(kept)
    }

    /// Writes what changed between the two in the database.
    async fn keep(
        &self,
        namespace: &str,
        before: &BTreeMap<String, String>,
        after: &BTreeMap<String, String>,
    ) -> Result<(), BlokError> {
        for (key, text) in after
            .iter()
            .filter(|(key, text)| before.get(*key) != Some(text))
        {
            let now = chrono::Utc::now().timestamp_millis();
            let record = MetadataRecord {
                namespace: namespace.to_owned(),
                key: key.clone(),
                value: json!({ "text": text }),
                updated_at_ms: u64::try_from(now).unwrap_or_default(),
            };
            self.kept.put(&record).await?;
        }
        for key in before.keys().filter(|key| !after.contains_key(*key)) {
            self.kept.delete(namespace, key).await?;
        }
        Ok(())
    }

    /// What the files say, no older than [`FRESH`].
    async fn read<T>(
        &self,
        look: impl FnOnce(&Copy) -> Result<T, BlokError>,
    ) -> Result<T, BlokError> {
        let mut state = self.state.lock().await;
        let stand = self.stand(&mut state, false).await?;
        let (copy, _) = self.copy(&mut state, &stand).await?;
        look(copy)
    }

    /// Does `work` on the files and commits what it changed. When somebody else's commit comes
    /// first, `work` is done again on theirs, where it may refuse: their file is not the one this
    /// person saw.
    async fn act(
        &self,
        act: Act<'_>,
        work: impl Fn(&Files) -> Result<Value, BlokError>,
    ) -> Result<Value, BlokError> {
        let mut state = self.state.lock().await;
        for _ in 0..TRIES {
            if let Some(answer) = self.once(&mut state, &act, &work).await? {
                return Ok(answer);
            }
            state.forget();
        }
        let why = "Others are saving at the same time. Save again.";
        Err(refuse("busy", ErrorCategory::Conflict, why.to_owned()))
    }

    async fn once(
        &self,
        state: &mut State,
        act: &Act<'_>,
        work: &impl Fn(&Files) -> Result<Value, BlokError>,
    ) -> Result<Option<Value>, BlokError> {
        let mut stand = self.stand(state, act.commit.is_some()).await?;
        if act.commit.is_some() && self.catch_up(&stand).await? {
            state.forget();
            stand = self.stand(state, true).await?;
        }
        let (copy, kept) = self.copy(state, &stand).await?;
        copy.reads(act.on)?;
        let mut answer = work(&copy.files)?;
        let changed = copy.changed()?;
        let more = changed.keys().any(|file| !file.starts_with(LAYOUT));
        if let Some(message) = act.commit.as_ref().filter(|_| more) {
            let made = self.commit(&stand, act.who, message, &changed).await;
            // The files have what the repository may not: they are read again.
            let Some(commit) = made.inspect_err(|_| state.copy = None)? else {
                state.copy = None;
                return Ok(None);
            };
            answer["commit"] = json!(commit);
            state.forget();
            if let Some(held) = &mut state.copy {
                held.commit = commit;
                held.copy.is_committed(changed)?;
            }
        }
        if let Some(Held { copy, .. }) = &state.copy {
            self.keep(DRAFTS_KEPT, &kept.drafts, &copy.drafts()?)
                .await?;
            let drawings = drawings(copy)?;
            self.keep(DRAWINGS_KEPT, &kept.drawings, &drawings).await?;
        }
        Ok(Some(answer))
    }

    /// Takes what was deployed since into Studio's branch, so a save is over it. Where the two do
    /// not join by themselves the branch stays as it is, and publishing says so.
    async fn catch_up(&self, stand: &Stand) -> Result<bool, BlokError> {
        if !stand.waiting().is_some_and(|(_, gap)| gap.behind) {
            return Ok(false);
        }
        let body = json!({
            "base": self.at.branch, "head": stand.base.commit,
            "commit_message": format!("Take {} into {}", self.at.base, self.at.branch),
        });
        let said = self.github.write(Method::POST, "merges", &body).await?;
        Ok(said.status == StatusCode::CREATED)
    }

    /// Commits `changed` to Studio's branch: the commit, or `None` when somebody else's came first.
    async fn commit(
        &self,
        stand: &Stand,
        who: &str,
        message: &str,
        changed: &BTreeMap<String, Option<String>>,
    ) -> Result<Option<String>, BlokError> {
        let entry = |(file, text): (&String, &Option<String>)| {
            let mut entry =
                json!({ "path": self.at.in_repository(file), "mode": "100644", "type": "blob" });
            match text {
                Some(text) => entry["content"] = json!(text),
                None => entry["sha"] = Value::Null,
            }
            entry
        };
        let entries: Vec<Value> = changed.iter().map(entry).collect();
        let body = json!({ "base_tree": stand.head().tree, "tree": entries });
        let said = self.github.write(Method::POST, "git/trees", &body).await?;
        let tree = github::sha(&self.github.done(said, "write the files")?)?;
        self.push(stand, who, message, &tree, &stand.parents())
            .await
    }

    /// A commit of `tree` at the end of Studio's branch.
    async fn push(
        &self,
        stand: &Stand,
        who: &str,
        message: &str,
        tree: &str,
        parents: &[&str],
    ) -> Result<Option<String>, BlokError> {
        let who = plain_name(who);
        let message = format!("{message}\n\nMade in BLOK Studio by {who}.\n");
        let new = NewCommit {
            tree,
            parents,
            message: &message,
            who: &who,
        };
        let commit = self.github.commit(&new).await?;
        let branch = &self.at.branch;
        let said = if stand.studio.is_some() {
            let body = json!({ "sha": commit, "force": false });
            let path = format!("git/refs/heads/{branch}");
            self.github.write(Method::PATCH, &path, &body).await?
        } else {
            let body = json!({ "sha": commit, "ref": format!("refs/heads/{branch}") });
            self.github.write(Method::POST, "git/refs", &body).await?
        };
        if said.status.is_success() {
            return Ok(Some(commit));
        }
        let now = self.github.tip(branch).await?.map(|tip| tip.commit);
        if now != stand.studio.as_ref().map(|tip| tip.commit.clone()) {
            return Ok(None);
        }
        if said.is_protected() {
            let why = format!(
                "The rules of {} do not let Studio write to {branch}. Leave blok-studio/* out of them.",
                self.at.repository
            );
            return Err(refuse("branch_protected", ErrorCategory::Conflict, why));
        }
        self.github.done(said, "move the branch")?;
        Err(github::strange("a branch"))
    }
}

/// What is shown of a changed file: GitHub sends its lines too.
fn file_shown(file: &Value) -> Value {
    json!({
        "filename": file["filename"], "previous_filename": file["previous_filename"],
        "status": file["status"], "additions": file["additions"], "deletions": file["deletions"],
    })
}

/// What is shown of a commit.
fn commit_shown(commit: &Value) -> Value {
    let (sha, commit) = (&commit["sha"], &commit["commit"]);
    let message = commit["message"].as_str().unwrap_or_default();
    let title: String = message
        .lines()
        .next()
        .unwrap_or_default()
        .chars()
        .take(200)
        .collect();
    let author = json!({ "name": commit["author"]["name"], "date": commit["author"]["date"] });
    json!({ "sha": sha, "commit": { "message": title, "author": author } })
}

struct FromPanel(Arc<GitToken>);

#[async_trait::async_trait]
impl SecretStore for FromPanel {
    fn resolve_connection(&self, _name: &str) -> Option<BTreeMap<String, String>> {
        Some(BTreeMap::from([("token".to_owned(), self.0.get())]))
    }
}

/// Puts the drafts and the drawings that wait in the copy, and takes out those that no longer do.
fn lay(copy: &Copy, kept: &Kept) -> Result<(), BlokError> {
    for file in copy.drafts()?.keys() {
        if !kept.drafts.contains_key(file) {
            copy.set(&format!("{DRAFTS}/{file}"), None)?;
        }
    }
    for (file, text) in &kept.drafts {
        copy.set(&format!("{DRAFTS}/{file}"), Some(text))?;
    }
    for file in drawings(copy)?.keys() {
        copy.set(file, copy.committed(file)?.as_deref())?;
    }
    for (file, text) in &kept.drawings {
        if copy::is_ours(file) && copy::fits(file, text) && is_drawn(copy, file) {
            copy.set(file, Some(text))?;
        }
    }
    Ok(())
}

/// Whether the drawing is of a workflow there is, or of the draft of one.
fn is_drawn(copy: &Copy, drawing: &str) -> bool {
    let name = drawing.strip_prefix(LAYOUT).unwrap_or_default();
    let name = name.strip_suffix(".json").unwrap_or(name);
    let there = |file: String| copy.path().join(file).is_file();
    [".json", ".rs", ".ts"]
        .iter()
        .any(|end| there(format!("workflows{name}{end}")))
        || there(format!("{DRAFTS}/workflows{name}.json"))
}

/// The drawings no commit has yet.
fn drawings(copy: &Copy) -> Result<BTreeMap<String, String>, BlokError> {
    let changed = copy.changed()?.into_iter();
    Ok(changed
        .filter(|(file, _)| file.starts_with(LAYOUT))
        .filter_map(|(file, text)| Some((file, text?)))
        .collect())
}

/// A person's or key's name as Git and GitHub take it: on one line, calling nobody, and with no
/// address, since others may read the repository. Who is only an address is what is before its `@`.
fn plain_name(who: &str) -> String {
    let named = who.split_whitespace().filter(|word| !word.contains('@'));
    let named = named.collect::<Vec<_>>().join(" ");
    let name = match named.as_str() {
        "" => who.split('@').next().unwrap_or_default(),
        named => named,
    };
    let fine = |c: &char| !c.is_control() && !matches!(c, '<' | '>');
    let name: String = name.chars().filter(fine).take(80).collect();
    match name.trim() {
        "" => "Studio".to_owned(),
        name => name.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::plain_name;

    #[test]
    fn a_commit_names_a_person_and_never_their_address() {
        for (who, name) in [
            ("Ana Reis", "Ana Reis"),
            ("ana@example.com", "ana"),
            ("Ana <ana@example.com>", "Ana"),
            ("<ana@example.com>", "ana"),
            ("Ana\nCo-Authored-By: x", "Ana Co-Authored-By: x"),
            (" @all ", "Studio"),
            ("", "Studio"),
        ] {
            assert_eq!(plain_name(who), name, "{who:?}");
        }
    }
}
