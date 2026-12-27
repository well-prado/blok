//! Hot reload for `blokctl dev`: watches `nodes/` and `workflows/` and swaps in what an edit
//! changed without dropping the server.
//!
//! - A handler edit restarts only that language's workers, after rebuilding it (compiled
//!   languages) or checking the edited files (interpreted ones). Requests already running finish
//!   on the old processes.
//! - A workflow edit reloads only the edited workflows and the ones that call them: the rest of
//!   the engine (nodes, checked shapes, plans) is kept, and the HTTP surface is swapped at once.
//!   With `--workers`, queues, crons, streams and channel triggers then run the new version; a job
//!   in progress finishes on the old one.
//! - A contract edit, a handler file added or removed, or an edit in `schemas/`, `queries/` or
//!   `templates/`, or in `blok.json`, rebuilds the engine (so does a workflow edit after `blok.lock`
//!   or the connections changed, or after a failed reload).
//! - A failed build, check or `blokctl check` is printed and the previous version keeps serving.
//!
//! The operating system's file events (inotify, `FSEvents`, kqueue, `ReadDirectoryChangesW`, through
//! `notify`) wake the watcher, which then scans modification times and waits for a burst of saves
//! to settle before it acts; with nothing edited it scans once every 5 s, for events a file system
//! never sends (some network and container mounts). Where events cannot be had, or with
//! `BLOK_DEV_WATCH=poll`, it polls: a full scan costs a stat per file, so it runs at most every 50
//! times its own duration (2% of a core: every 250 ms up to a few thousand files, then less often,
//! at least every 2 s), while the files edited last are checked every 250 ms.
//! `BLOK_DEV_WATCH=0` turns it off.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime};

use axum::Router;
use axum::extract::Request;
use axum::response::Response;
use blok_domain::BlokError;
use blok_triggers::{LocalWorkerKind, PolyLang, PolyglotWorkers, Reload};
use tokio::sync::watch;
use tokio::task::JoinSet;
use tower::ServiceExt;

use crate::commands::dev::{
    BuiltServerBundle, Loaded, ServeApp, ServerParts, assemble_server, serve_generation,
};
use crate::commands::dev_generation::{Generation, Settings, WorkflowEdit};
use crate::commands::workflow::SharedWorkers;
use crate::project::BlokProjectConfig;

const POLL: Duration = Duration::from_millis(250);
const SETTLE: Duration = Duration::from_millis(150);
/// A full scan waits at least this many times its own duration after the last one.
const SCAN_SPACING: u32 = 50;
const MAX_FULL_SCAN_GAP: Duration = Duration::from_secs(2);
/// How many of the files edited last are checked on every poll.
const HOT_FILES: usize = 32;
/// Contracts, handlers and workflows.
const WATCHED_ROOTS: [&str; 3] = ["nodes", "lib", "workflows"];
/// What contracts `$ref` (`schemas/`) and system nodes read (`queries/`, `templates/`): every file.
const DATA_ROOTS: [&str; 3] = ["schemas", "queries", "templates"];
/// The project's settings: what the workflows run under is read from it with each engine.
const SETTINGS_FILE: &str = "blok.json";
/// What a failed reload of the workflows and contracts is kept under.
const ENGINE: &str = "engine";
const SKIPPED_DIRS: [&str; 4] = ["node_modules", "__pycache__", "target", "build"];
/// With file events, how long the watcher waits for one before it scans anyway.
const SAFETY_SCAN: Duration = Duration::from_secs(5);

/// Whether `blokctl dev` watches the project (`BLOK_DEV_WATCH=0` turns it off).
pub(crate) fn enabled() -> bool {
    !std::env::var("BLOK_DEV_WATCH").is_ok_and(|v| v.trim() == "0")
}

/// Whether `BLOK_DEV_WATCH=poll` asks for polling instead of the operating system's file events.
fn polling_asked() -> bool {
    std::env::var("BLOK_DEV_WATCH").is_ok_and(|v| v.trim().eq_ignore_ascii_case("poll"))
}

/// The operating system's file events for the watched folders: each one wakes `wake`. Dropping
/// it stops them.
struct FileEvents {
    _watcher: notify::RecommendedWatcher,
    wake: Arc<tokio::sync::Notify>,
}

/// Starts file events on every watched folder that exists and on the project folder itself (so
/// a `schemas/` made later is seen), or `None` where the platform gives none.
fn file_events(project_dir: &Path) -> Option<FileEvents> {
    use notify::{EventKind, RecursiveMode, Watcher};
    let wake = Arc::new(tokio::sync::Notify::new());
    let signal = Arc::clone(&wake);
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        // A read changes nothing; an error may mean events were lost, so scan.
        if !event.is_ok_and(|event| matches!(event.kind, EventKind::Access(_))) {
            signal.notify_one();
        }
    })
    .ok()?;
    for root in WATCHED_ROOTS.iter().chain(DATA_ROOTS.iter()) {
        let dir = project_dir.join(root);
        if dir.is_dir() {
            watcher.watch(&dir, RecursiveMode::Recursive).ok()?;
        }
    }
    watcher
        .watch(project_dir, RecursiveMode::NonRecursive)
        .ok()?;
    Some(FileEvents {
        _watcher: watcher,
        wake,
    })
}

/// The router `dev` serves, replaced as a whole on every engine reload. A request runs on the
/// router that was current when it arrived, so a swap never cuts one off.
#[derive(Debug, Clone)]
struct HotRouter(Arc<RwLock<Router>>);

impl HotRouter {
    fn current(&self) -> Router {
        self.0
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Serves `router` from now on and drops the previous one off the async workers: with
    /// thousands of routes that takes a while.
    fn replace(&self, router: Router) {
        let old = std::mem::replace(
            &mut *self.0.write().unwrap_or_else(PoisonError::into_inner),
            router,
        );
        tokio::task::spawn_blocking(move || drop(old));
    }

    /// The service the listener runs: hands every request to the current router.
    fn service(&self) -> Router {
        let hot = self.clone();
        Router::new().fallback(move |req: Request| route(hot.current(), req))
    }
}

async fn route(router: Router, req: Request) -> Response {
    match router.oneshot(req).await {
        Ok(response) => response,
        Err(never) => match never {},
    }
}

/// Modification time and size of every watched file.
type Snapshot = BTreeMap<PathBuf, (Option<SystemTime>, u64)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Change {
    Added,
    Modified,
    Removed,
}

fn scan(project_dir: &Path) -> Snapshot {
    let mut files = BTreeMap::new();
    for root in WATCHED_ROOTS {
        walk(&project_dir.join(root), false, &mut files);
    }
    for root in DATA_ROOTS {
        walk(&project_dir.join(root), true, &mut files);
    }
    let settings = project_dir.join(SETTINGS_FILE);
    if let Ok(meta) = std::fs::metadata(&settings) {
        files.insert(settings, (meta.modified().ok(), meta.len()));
    }
    files
}

/// Collects contracts, workflows and handler sources (every file with `all`); hidden entries
/// (editor swap files, `.DS_Store`) and dependency or build folders are skipped, and symlinked
/// folders are not followed.
fn walk(dir: &Path, all: bool, files: &mut Snapshot) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let (Ok(kind), false) = (entry.file_type(), name.starts_with('.')) else {
            continue;
        };
        let path = entry.path();
        if kind.is_dir() {
            if !SKIPPED_DIRS.contains(&name.as_ref()) {
                walk(&path, all, files);
            }
        } else if (all || is_watched_file(&path))
            && let Ok(meta) = entry.metadata()
        {
            files.insert(path, (meta.modified().ok(), meta.len()));
        }
    }
}

fn is_watched_file(path: &Path) -> bool {
    let ext = extension(path);
    ext == "json" || !langs_for_extension(ext).is_empty()
}

fn extension(path: &Path) -> &str {
    path.extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
}

fn diff(old: &Snapshot, new: &Snapshot) -> Vec<(PathBuf, Change)> {
    let mut changes: Vec<(PathBuf, Change)> = new
        .iter()
        .filter_map(|(path, stamp)| match old.get(path) {
            None => Some((path.clone(), Change::Added)),
            Some(before) if before != stamp => Some((path.clone(), Change::Modified)),
            Some(_) => None,
        })
        .collect();
    changes.extend(
        old.keys()
            .filter(|path| !new.contains_key(*path))
            .map(|path| (path.clone(), Change::Removed)),
    );
    changes
}

/// The workers one language runs on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum WorkerLang {
    Script(LocalWorkerKind),
    Poly(PolyLang),
}

impl WorkerLang {
    const fn runtime_id(self) -> &'static str {
        match self {
            Self::Script(kind) => kind.runtime_id(),
            Self::Poly(lang) => lang.runtime_id(),
        }
    }
}

/// The languages a file with this extension can belong to (JavaScript runs on Node.js or Bun).
fn langs_for_extension(ext: &str) -> Vec<WorkerLang> {
    match ext {
        "js" | "mjs" | "cjs" | "ts" => vec![
            WorkerLang::Script(LocalWorkerKind::NodeJs),
            WorkerLang::Script(LocalWorkerKind::Bun),
        ],
        "py" => vec![WorkerLang::Script(LocalWorkerKind::Python3)],
        _ => PolyLang::ALL
            .into_iter()
            .filter(|lang| lang.extensions().contains(&ext))
            .map(WorkerLang::Poly)
            .collect(),
    }
}

/// What one settled batch of edits needs.
#[derive(Debug, Default, PartialEq, Eq)]
struct ReloadPlan {
    /// A contract or data file changed, or a handler file appeared or went away: the whole
    /// engine is rebuilt.
    engine: bool,
    /// Workflow files edited, added or removed.
    workflows: Vec<WorkflowEdit>,
    /// Languages whose sources changed, with the edited (not deleted) files to check.
    langs: BTreeMap<WorkerLang, Vec<PathBuf>>,
    /// Every file written, to say which one is at fault.
    edited: Vec<PathBuf>,
}

fn plan(project_dir: &Path, changes: &[(PathBuf, Change)]) -> ReloadPlan {
    let mut plan = ReloadPlan::default();
    for (path, change) in changes {
        let rel = path.strip_prefix(project_dir).unwrap_or(path);
        if *change != Change::Removed {
            plan.edited.push(path.clone());
        }
        if DATA_ROOTS.iter().any(|dir| rel.starts_with(dir)) || rel == Path::new(SETTINGS_FILE) {
            plan.engine = true;
            continue;
        }
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy())
            .unwrap_or_default();
        if name.ends_with(".contract.json") {
            plan.engine = true;
            continue;
        }
        if rel.starts_with("workflows") {
            let test_file = crate::project::is_workflow_test_file(path);
            if !test_file && [".json", ".rs", ".ts"].iter().any(|s| name.ends_with(s)) {
                plan.workflows.push(match change {
                    Change::Removed => WorkflowEdit::Removed(path.clone()),
                    Change::Added | Change::Modified => WorkflowEdit::Written(path.clone()),
                });
            }
            continue;
        }
        let langs = langs_for_extension(extension(path));
        plan.engine |= *change != Change::Modified && !langs.is_empty();
        for lang in langs {
            let files = plan.langs.entry(lang).or_default();
            if *change != Change::Removed {
                files.push(path.clone());
            }
        }
    }
    plan
}

/// The files edited last, newest first: checked on every poll, between full scans.
#[derive(Debug, Default)]
struct HotFiles(VecDeque<PathBuf>);

impl HotFiles {
    /// Whether one of them changed since `snapshot` (a full scan).
    fn changed(&self, snapshot: &Snapshot) -> bool {
        self.0.iter().any(|path| {
            let now = std::fs::metadata(path)
                .ok()
                .map(|meta| (meta.modified().ok(), meta.len()));
            now.as_ref() != snapshot.get(path)
        })
    }

    fn remember(&mut self, changes: &[(PathBuf, Change)]) {
        for (path, change) in changes {
            self.0.retain(|hot| hot != path);
            if *change != Change::Removed {
                self.0.push_front(path.clone());
            }
        }
        self.0.truncate(HOT_FILES);
    }
}

/// Watches the project and applies each settled batch of edits to the running server.
pub(crate) struct DevReloader {
    parts: ServerParts,
    workers: SharedWorkers,
    router: HotRouter,
    snapshot: Snapshot,
    hot: HotFiles,
    /// What is served now, when the last reload succeeded: a workflow edit reloads only itself
    /// on it. `None` after a failed reload, so the next one reads everything again.
    generation: Option<Generation>,
    /// Tells the background workers (`--workers`) what to run from now on.
    served: watch::Sender<Loaded>,
}

impl DevReloader {
    /// Takes the first snapshot before the listener opens (so an edit made right after boot is
    /// never missed), starts watching in the background and returns what the listener serves.
    pub(crate) fn start(
        parts: ServerParts,
        mut workers: SharedWorkers,
        bundle: BuiltServerBundle,
    ) -> ServeApp {
        workers.polyglot.clone_from(&bundle.polyglot);
        let generation = Some(bundle.generation.clone());
        let mut app = ServeApp::from(bundle);
        let served = watch::Sender::new(app.loaded.borrow().clone());
        app.loaded = served.subscribe();
        let router = HotRouter(Arc::new(RwLock::new(std::mem::take(&mut app.router))));
        app.router = router.service();
        let snapshot = scan(&parts.project_dir);
        eprintln!(
            "blok: watching nodes/ and workflows/ for changes (BLOK_DEV_WATCH=0 turns it off)"
        );
        let reloader = Self {
            parts,
            workers,
            router,
            snapshot,
            hot: HotFiles::default(),
            generation,
            served,
        };
        tokio::spawn(reloader.watch());
        app
    }

    async fn watch(self) {
        let events = if polling_asked() {
            None
        } else {
            file_events(&self.parts.project_dir)
        };
        match events {
            Some(events) => self.watch_events(events).await,
            None => self.poll().await,
        }
    }

    /// Scans when the file system says something changed (events that come while a batch is
    /// applied wake the next scan at once), and every `SAFETY_SCAN` regardless.
    async fn watch_events(mut self, events: FileEvents) {
        loop {
            let _woken = tokio::time::timeout(SAFETY_SCAN, events.wake.notified()).await;
            let latest = scan_off_thread(&self.parts.project_dir).await;
            if let Some(changes) = self.settled_changes(latest).await {
                let plan = plan(&self.parts.project_dir, &changes);
                self.apply(plan).await;
            }
        }
    }

    async fn poll(mut self) {
        let mut next_full_scan = Instant::now();
        loop {
            tokio::time::sleep(POLL).await;
            if Instant::now() < next_full_scan && !self.hot.changed(&self.snapshot) {
                continue;
            }
            let started = Instant::now();
            let latest = scan_off_thread(&self.parts.project_dir).await;
            next_full_scan = Instant::now() + full_scan_gap(started.elapsed());
            if let Some(changes) = self.settled_changes(latest).await {
                self.hot.remember(&changes);
                let plan = plan(&self.parts.project_dir, &changes);
                self.apply(plan).await;
            }
        }
    }

    /// The edits since the last batch, from the fresh scan `latest`, once two scans in a row agree: editors save in bursts
    /// (temporary file, rename, metadata), and a half-written file must not be built.
    async fn settled_changes(
        &mut self,
        latest: Option<Snapshot>,
    ) -> Option<Vec<(PathBuf, Change)>> {
        let mut latest = latest?;
        if latest == self.snapshot {
            return None;
        }
        loop {
            tokio::time::sleep(SETTLE).await;
            let next = scan_off_thread(&self.parts.project_dir).await?;
            if next == latest {
                break;
            }
            latest = next;
        }
        let changes = diff(&self.snapshot, &latest);
        self.snapshot = latest;
        Some(changes)
    }

    async fn apply(&mut self, plan: ReloadPlan) {
        let mut langs = plan.langs;
        let outcome = if plan.engine {
            Some(self.swap_engine(&plan.edited).await)
        } else if plan.workflows.is_empty() {
            None
        } else {
            Some(self.swap_workflows(&plan.workflows, &plan.edited).await)
        };
        match outcome {
            Some(Ok(fresh)) => {
                self.tell(ENGINE, &plan.edited, None);
                langs.retain(|lang, _| !fresh.contains(lang));
            }
            Some(Err(err)) => {
                self.generation = None;
                self.tell(ENGINE, &plan.edited, Some(&err));
                eprintln!(
                    "blok: reload failed, still serving the previous version\nerror [{}]: {}",
                    err.code, err.message
                );
            }
            None => {}
        }
        for (lang, changed) in langs {
            let started = Instant::now();
            let outcome = match lang {
                WorkerLang::Script(kind) => self.workers.pool.reload(kind, &changed).await,
                WorkerLang::Poly(poly) => match &self.workers.polyglot {
                    Some(workers) => workers.reload(poly, &changed).await,
                    None => Reload::NotRunning,
                },
            };
            report(lang.runtime_id(), &outcome, started);
            self.tell(lang.runtime_id(), &changed, trouble(&outcome));
        }
    }

    /// Tells Studio how the reload of `of` went.
    fn tell(&self, of: &str, edited: &[PathBuf], err: Option<&BlokError>) {
        if let Some(files) = &self.parts.files {
            files.reloaded(of, edited, err);
        }
    }

    /// Assembles a new engine and HTTP surface from the files on disk, builds the languages it
    /// does not inherit, then swaps it in. Returns the languages built from scratch.
    async fn swap_engine(&mut self, edited: &[PathBuf]) -> Result<BTreeSet<WorkerLang>, BlokError> {
        let started = Instant::now();
        let bundle = assemble_server(&self.parts, &self.workers).await?;
        let fresh = match &bundle.polyglot {
            Some(next) => warm_fresh(next, self.workers.polyglot.as_deref()).await,
            None => BTreeMap::new(),
        };
        for (lang, outcome) in &fresh {
            self.tell(lang.runtime_id(), edited, trouble(outcome));
        }
        let workflows = bundle.generation.workflows.len();
        self.workers.polyglot.clone_from(&bundle.polyglot);
        self.served.send_replace(Loaded::from(&bundle.generation));
        self.generation = Some(bundle.generation);
        self.router.replace(bundle.server.into_router());
        eprintln!(
            "blok: reloaded {workflows} workflow(s) ({} ms)",
            started.elapsed().as_millis()
        );
        Ok(fresh.into_keys().map(WorkerLang::Poly).collect())
    }

    /// Reloads only the edited workflow files on the current generation and swaps the HTTP
    /// surface; the whole engine when there is none or the settings changed since it was built.
    async fn swap_workflows(
        &mut self,
        edits: &[WorkflowEdit],
        edited: &[PathBuf],
    ) -> Result<BTreeSet<WorkerLang>, BlokError> {
        let settings = Settings::read(&self.parts.project_dir);
        let Some(current) = self
            .generation
            .take()
            .filter(|g| g.same_settings(&settings))
        else {
            return self.swap_engine(edited).await;
        };
        let started = Instant::now();
        let project = BlokProjectConfig::load(&self.parts.project_dir)?;
        let next = current.edited(edits)?;
        let bundle = serve_generation(&self.parts, &project, next, None).await?;
        self.served.send_replace(Loaded::from(&bundle.generation));
        self.generation = Some(bundle.generation);
        self.router.replace(bundle.server.into_router());
        eprintln!(
            "blok: reloaded {} edited workflow file(s) ({} ms)",
            edits.len(),
            started.elapsed().as_millis()
        );
        Ok(BTreeSet::new())
    }
}

/// How long to wait before the next full scan, given what the last one took.
fn full_scan_gap(last_scan: Duration) -> Duration {
    (last_scan * SCAN_SPACING).clamp(POLL, MAX_FULL_SCAN_GAP)
}

async fn scan_off_thread(project_dir: &Path) -> Option<Snapshot> {
    let dir = project_dir.to_path_buf();
    tokio::task::spawn_blocking(move || scan(&dir)).await.ok()
}

/// Builds and starts, in parallel, the languages `next` does not inherit from `prev`. One that
/// fails keeps serving `prev`'s last good build when there is one.
async fn warm_fresh(
    next: &Arc<PolyglotWorkers>,
    prev: Option<&PolyglotWorkers>,
) -> BTreeMap<PolyLang, Reload> {
    let fresh: BTreeSet<PolyLang> = next
        .languages()
        .into_iter()
        .filter(|lang| !prev.is_some_and(|p| next.inherits(p, *lang)))
        .collect();
    let started = Instant::now();
    let mut tasks = JoinSet::new();
    let mut outcomes = BTreeMap::new();
    for lang in fresh {
        let workers = Arc::clone(next);
        tasks.spawn(async move { (lang, workers.warm(lang).await) });
    }
    while let Some(joined) = tasks.join_next().await {
        let Ok((lang, result)) = joined else {
            continue;
        };
        let outcome = match result {
            Ok(()) => Reload::Swapped,
            Err(err) if prev.is_some_and(|p| next.adopt(p, lang)) => Reload::KeptPrevious(err),
            Err(err) => Reload::Failed(err),
        };
        report(lang.runtime_id(), &outcome, started);
        outcomes.insert(lang, outcome);
    }
    outcomes
}

/// Why the edited files are not the ones that run.
fn trouble(outcome: &Reload) -> Option<&BlokError> {
    match outcome {
        Reload::KeptPrevious(err) | Reload::Failed(err) => Some(err),
        Reload::Swapped | Reload::NotRunning => None,
    }
}

fn report(runtime_id: &str, outcome: &Reload, started: Instant) {
    let ms = started.elapsed().as_millis();
    match outcome {
        Reload::Swapped => eprintln!("blok: {runtime_id} reloaded ({ms} ms)"),
        Reload::NotRunning => {}
        Reload::KeptPrevious(err) => eprintln!(
            "blok: {runtime_id} reload failed, still serving the last good build\nerror [{}]: {}",
            err.code, err.message
        ),
        Reload::Failed(err) => eprintln!(
            "blok: {runtime_id} nodes are unavailable until they build\nerror [{}]: {}",
            err.code, err.message
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(path: &Path, body: &str) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, body).unwrap();
    }

    #[test]
    fn handler_edits_reload_one_language_and_structure_edits_rebuild_the_engine() {
        let dir = Path::new("/p");
        let go = dir.join("nodes/v1/a/a.go");
        let rb = dir.join("nodes/v1/b/b.rb");
        let ts = dir.join("nodes/v1/c/c.ts");
        let edits = plan(
            dir,
            &[
                (go.clone(), Change::Modified),
                (rb.clone(), Change::Modified),
                (ts.clone(), Change::Modified),
                (dir.join("nodes/v1/a/notes.md"), Change::Modified),
            ],
        );
        assert!(!edits.engine);
        assert_eq!(
            edits.langs[&WorkerLang::Poly(PolyLang::Go)],
            vec![go.clone()]
        );
        assert_eq!(edits.langs[&WorkerLang::Poly(PolyLang::Ruby)], vec![rb]);
        assert_eq!(
            edits.langs[&WorkerLang::Script(LocalWorkerKind::Bun)],
            vec![ts]
        );
        assert_eq!(edits.langs.len(), 4, "{edits:?}");

        let contract = plan(
            dir,
            &[(dir.join("nodes/v1/a/a.contract.json"), Change::Modified)],
        );
        assert!(contract.engine && contract.langs.is_empty());
        // A workflow file reloads only itself (BLOK-181), whatever language it is written in.
        let json_wf = dir.join("workflows/v1/w/w.json");
        let workflow = plan(dir, &[(json_wf.clone(), Change::Added)]);
        assert!(
            !workflow.engine && workflow.langs.is_empty(),
            "{workflow:?}"
        );
        assert_eq!(workflow.workflows, [WorkflowEdit::Written(json_wf.clone())]);
        let gone = plan(dir, &[(json_wf.clone(), Change::Removed)]);
        assert_eq!(gone.workflows, [WorkflowEdit::Removed(json_wf)]);
        for file in ["workflows/v1/w/w.rs", "workflows/v1/w/w.ts"] {
            let edit = plan(dir, &[(dir.join(file), Change::Modified)]);
            assert!(!edit.engine && edit.langs.is_empty(), "{edit:?}");
            assert_eq!(edit.workflows.len(), 1, "{edit:?}");
        }
        // With a contract in the batch, the whole engine is rebuilt.
        let both = plan(
            dir,
            &[
                (dir.join("workflows/v1/w/w.json"), Change::Modified),
                (dir.join("nodes/v1/a/a.contract.json"), Change::Modified),
            ],
        );
        assert!(both.engine, "{both:?}");
        let removed = plan(dir, &[(go, Change::Removed)]);
        assert!(removed.engine);
        assert_eq!(
            removed.langs[&WorkerLang::Poly(PolyLang::Go)],
            Vec::<PathBuf>::new()
        );
    }

    #[test]
    fn scan_sees_edits_additions_and_removals_but_not_hidden_or_unrelated_files() {
        let dir = std::env::temp_dir().join(format!("blok-dev-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let handler = dir.join("nodes/v1/a/a.go");
        touch(&handler, "package a");
        touch(&dir.join("nodes/v1/a/.a.go.swp"), "x");
        touch(&dir.join("nodes/v1/a/README.md"), "x");
        touch(&dir.join("nodes/v1/a/node_modules/x/index.js"), "x");
        touch(&dir.join("workflows/v1/w/w.json"), "{}");
        let before = scan(&dir);
        assert_eq!(before.len(), 2, "{before:?}");

        touch(&handler, "package a // v2");
        touch(&dir.join("nodes/v1/b/b.rb"), "def execute(i, c) = {}");
        std::fs::remove_file(dir.join("workflows/v1/w/w.json")).unwrap();
        let mut changes = diff(&before, &scan(&dir));
        changes.sort();
        assert_eq!(
            changes,
            [
                (handler, Change::Modified),
                (dir.join("nodes/v1/b/b.rb"), Change::Added),
                (dir.join("workflows/v1/w/w.json"), Change::Removed),
            ]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn data_files_are_watched_and_rebuild_the_engine() {
        let dir = std::env::temp_dir().join(format!("blok-dev-data-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        touch(&dir.join("queries/sales/top.sql"), "SELECT 1");
        touch(&dir.join("templates/emails/hi.html"), "<p>hi</p>");
        touch(&dir.join("schemas/order.json"), "{}");
        touch(&dir.join("templates/.hi.html.swp"), "x");
        let found: Vec<PathBuf> = scan(&dir).into_keys().collect();
        assert_eq!(
            found,
            [
                dir.join("queries/sales/top.sql"),
                dir.join("schemas/order.json"),
                dir.join("templates/emails/hi.html"),
            ]
        );
        for path in found {
            let edit = plan(&dir, &[(path.clone(), Change::Modified)]);
            assert!(edit.engine && edit.langs.is_empty(), "{path:?}: {edit:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn file_events_wake_the_watcher_on_an_edit() {
        let dir = std::env::temp_dir().join(format!("blok-dev-events-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("nodes/v1/greet")).unwrap();
        let Some(events) = file_events(&dir) else {
            return; // a platform without file events polls instead
        };
        touch(
            &dir.join("nodes/v1/greet/greet.mjs"),
            "export default () => ({});",
        );
        let woken = tokio::time::timeout(Duration::from_secs(5), events.wake.notified()).await;
        assert!(woken.is_ok(), "no file event within 5 s");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_slow_scan_runs_less_often_but_at_least_every_two_seconds() {
        assert_eq!(full_scan_gap(Duration::from_millis(2)), POLL);
        assert_eq!(
            full_scan_gap(Duration::from_millis(10)),
            Duration::from_millis(500)
        );
        assert_eq!(full_scan_gap(Duration::from_secs(1)), MAX_FULL_SCAN_GAP);
    }

    #[test]
    fn a_file_edited_last_is_seen_without_a_full_scan() {
        let dir = std::env::temp_dir().join(format!("blok-dev-hot-files-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let wf = dir.join("workflows/v1/w/w.json");
        touch(&wf, "{}");
        let mut hot = HotFiles::default();
        hot.remember(&[(wf.clone(), Change::Added)]);
        let snapshot = scan(&dir);
        assert!(!hot.changed(&snapshot));
        touch(&wf, "{ \"name\": \"w\" }");
        assert!(hot.changed(&snapshot));
        hot.remember(&[(wf.clone(), Change::Removed)]);
        assert!(!hot.changed(&snapshot));
        let many: Vec<_> = (0..40)
            .map(|i| (dir.join(format!("nodes/{i}.mjs")), Change::Modified))
            .collect();
        hot.remember(&many);
        assert_eq!(hot.0.len(), HOT_FILES);
        assert_eq!(hot.0[0], dir.join("nodes/39.mjs"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
