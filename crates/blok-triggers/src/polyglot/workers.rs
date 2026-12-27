//! The polyglot workers of one project: one generation per language, built lazily and swappable
//! in place, so `blokctl dev` can rebuild one language without touching the others.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use blok_domain::BlokError;
use blok_engine::NodeContext;
use serde_json::Value;
use tokio::sync::{Mutex, OnceCell};

use super::{
    PolyHandler, PolyLang, PolyWorkers, PolyglotHost, build, deps, parts, poly_build_dir,
    prepare_lang,
};
use crate::local_worker::{PersistentLocalWorker, Reload, WorkerLaunch};
use crate::syntax_check::check_handler_syntax;

/// A built language: how to start its worker and the persistent pool started from that.
#[derive(Debug)]
struct Live {
    launch: Arc<WorkerLaunch>,
    pool: Arc<PersistentLocalWorker>,
}

type LiveCell = OnceCell<Result<Arc<Live>, BlokError>>;

/// One generation of a language: the handlers it is built from and, once built, its workers.
#[derive(Debug)]
struct LangState {
    handlers: Vec<PolyHandler>,
    /// The contracts' `uses` when this generation was made: a change rebuilds (ADR 0042).
    uses: Uses,
    live: LiveCell,
}

/// `uses.packages` by node, and `uses.modules` in the order of the handlers.
type Uses = (
    Option<BTreeMap<String, BTreeMap<String, String>>>,
    Vec<Vec<String>>,
);

fn uses_of(handlers: &[PolyHandler]) -> Uses {
    let modules = handlers.iter().map(|h| parts::modules_of(&h.path));
    (deps::uses_of(handlers).ok(), modules.collect())
}

impl LangState {
    fn unbuilt(handlers: Vec<PolyHandler>) -> Arc<Self> {
        Arc::new(Self {
            uses: uses_of(&handlers),
            handlers,
            live: OnceCell::new(),
        })
    }

    fn built(handlers: Vec<PolyHandler>, live: Result<Arc<Live>, BlokError>) -> Arc<Self> {
        Arc::new(Self {
            uses: uses_of(&handlers),
            handlers,
            live: OnceCell::new_with(Some(live)),
        })
    }

    fn good(&self) -> Option<Arc<Live>> {
        match self.live.get() {
            Some(Ok(live)) => Some(Arc::clone(live)),
            _ => None,
        }
    }
}

/// The polyglot workers of one project. A language is built the first time one of its nodes runs
/// (or when it is warmed), exactly once, even under concurrent requests: `blokctl run` only pays
/// for the languages it touches; `dev`/`serve` warm everything in the background at boot.
#[derive(Debug)]
pub struct PolyglotWorkers {
    project_dir: PathBuf,
    host: Option<Arc<dyn PolyglotHost>>,
    langs: RwLock<BTreeMap<PolyLang, Arc<LangState>>>,
    reloading: Mutex<()>,
}

impl PolyglotWorkers {
    pub fn new(project_dir: impl Into<PathBuf>, handlers: Vec<PolyHandler>) -> Self {
        let langs = by_lang(handlers)
            .into_iter()
            .map(|(lang, list)| (lang, LangState::unbuilt(list)))
            .collect();
        Self::with_langs(project_dir.into(), None, langs)
    }

    /// These workers built and started by `host` (see [`PolyglotHost`]); kept by every next generation.
    #[must_use]
    pub fn hosted_by(mut self, host: Arc<dyn PolyglotHost>) -> Self {
        self.host = Some(host);
        self
    }

    fn with_langs(
        project_dir: PathBuf,
        host: Option<Arc<dyn PolyglotHost>>,
        langs: BTreeMap<PolyLang, Arc<LangState>>,
    ) -> Self {
        Self {
            project_dir,
            host,
            langs: RwLock::new(langs),
            reloading: Mutex::new(()),
        }
    }

    /// The workers of the next engine after the project changed: a language whose handler list is
    /// the same keeps its build and its warm workers; a new or changed one starts unbuilt.
    pub fn next_generation(&self, handlers: Vec<PolyHandler>) -> Self {
        let current = self.read();
        let langs = by_lang(handlers)
            .into_iter()
            .map(|(lang, list)| {
                let state = current
                    .get(&lang)
                    .filter(|state| state.handlers == list && state.uses == uses_of(&list))
                    .map_or_else(|| LangState::unbuilt(list), Arc::clone);
                (lang, state)
            })
            .collect();
        Self::with_langs(self.project_dir.clone(), self.host.clone(), langs)
    }

    /// Whether `lang` carries over `prev`'s build unchanged (see [`Self::next_generation`]).
    pub fn inherits(&self, prev: &Self, lang: PolyLang) -> bool {
        match (self.state(lang), prev.state(lang)) {
            (Some(next), Some(old)) => Arc::ptr_eq(&next, &old),
            _ => false,
        }
    }

    /// Serves `lang` with `prev`'s last good build while keeping this generation's handler list, so
    /// the next reload builds every handler again. False when `prev` has no good build to give.
    pub fn adopt(&self, prev: &Self, lang: PolyLang) -> bool {
        let (Some(good), Some(state)) = (prev.state(lang).and_then(|s| s.good()), self.state(lang))
        else {
            return false;
        };
        self.write()
            .insert(lang, LangState::built(state.handlers.clone(), Ok(good)));
        true
    }

    pub fn languages(&self) -> Vec<PolyLang> {
        self.read().keys().copied().collect()
    }

    /// The worker launch for `lang`, building it on first use.
    pub async fn launch(&self, lang: PolyLang) -> Result<Arc<WorkerLaunch>, BlokError> {
        self.live(lang).await.map(|live| Arc::clone(&live.launch))
    }

    /// Builds `lang` if needed and starts its first worker process, waiting until it answers, so
    /// no user request pays for the build, the interpreter boot or a first-launch OS check.
    pub async fn warm(&self, lang: PolyLang) -> Result<(), BlokError> {
        self.live(lang).await?.pool.prewarm().await
    }

    /// Prepares every language, one after another, and reports each outcome.
    pub async fn warm_all(&self) -> PolyWorkers {
        let mut out = BTreeMap::new();
        for lang in self.languages() {
            out.insert(lang, self.launch(lang).await);
        }
        out
    }

    /// Runs the handler at `path` on the current workers of `lang`.
    pub async fn execute(
        &self,
        lang: PolyLang,
        node_id: &str,
        path: &Path,
        input: &Value,
        ctx: &NodeContext,
    ) -> Result<Value, BlokError> {
        let live = self.live(lang).await.map_err(|mut err| {
            node_id.clone_into(&mut err.node);
            err
        })?;
        live.pool.execute(node_id, path, input, ctx).await
    }

    /// Rebuilds `lang` from its handlers as they are on disk now and swaps the new build in once
    /// its first worker answers; requests already running finish on the previous workers, which
    /// exit after the last one. `changed` files are syntax-checked first for languages loaded from
    /// source. A failed build never replaces a good one.
    pub async fn reload(&self, lang: PolyLang, changed: &[PathBuf]) -> Reload {
        let _one_at_a_time = self.reloading.lock().await;
        let Some(current) = self.state(lang) else {
            return Reload::NotRunning;
        };
        match self.rebuild(lang, &current.handlers, changed).await {
            Ok(live) => {
                let next = LangState::built(current.handlers.clone(), Ok(live));
                self.write().insert(lang, next);
                Reload::Swapped
            }
            Err(err) if current.good().is_some() => Reload::KeptPrevious(err),
            Err(err) => {
                let next = LangState::built(current.handlers.clone(), Err(err.clone()));
                self.write().insert(lang, next);
                Reload::Failed(err)
            }
        }
    }

    async fn rebuild(
        &self,
        lang: PolyLang,
        handlers: &[PolyHandler],
        changed: &[PathBuf],
    ) -> Result<Arc<Live>, BlokError> {
        for path in changed {
            check_handler_syntax(lang.runtime_id(), path).await?;
        }
        let live = self.build_live(lang, handlers).await?;
        live.pool.prewarm().await?;
        Ok(live)
    }

    async fn live(&self, lang: PolyLang) -> Result<Arc<Live>, BlokError> {
        let Some(state) = self.state(lang) else {
            return Err(build::error(
                lang,
                "invalid_handler",
                format!("This project has no {} handlers.", lang.slug()),
            ));
        };
        state
            .live
            .get_or_init(|| self.build_live(lang, &state.handlers))
            .await
            .clone()
    }

    async fn build_live(
        &self,
        lang: PolyLang,
        handlers: &[PolyHandler],
    ) -> Result<Arc<Live>, BlokError> {
        let build_dir = match &self.host {
            Some(host) => host.build_dir(&self.project_dir, lang),
            None => poly_build_dir(&self.project_dir, lang),
        };
        let refs: Vec<&PolyHandler> = handlers.iter().collect();
        let lock = build_lock(&build_dir);
        let launch = {
            let _one_build_at_a_time = lock.lock().await;
            prepare_lang(lang, &build_dir, &refs).await?
        };
        let launch = Arc::new(match &self.host {
            Some(host) => host.launch(lang, launch),
            None => launch,
        });
        let pool = Arc::new(PersistentLocalWorker::new(Arc::clone(&launch)));
        Ok(Arc::new(Live { launch, pool }))
    }

    fn state(&self, lang: PolyLang) -> Option<Arc<LangState>> {
        self.read().get(&lang).cloned()
    }

    fn read(&self) -> RwLockReadGuard<'_, BTreeMap<PolyLang, Arc<LangState>>> {
        self.langs.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> RwLockWriteGuard<'_, BTreeMap<PolyLang, Arc<LangState>>> {
        self.langs.write().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One lock per build directory in this process: an edit can trigger a rebuild while the boot
/// warm-up of the same language is still compiling into the same directory.
fn build_lock(build_dir: &Path) -> Arc<Mutex<()>> {
    type Locks = std::sync::Mutex<BTreeMap<PathBuf, Arc<Mutex<()>>>>;
    static LOCKS: OnceLock<Locks> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Locks::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    Arc::clone(locks.entry(build_dir.to_path_buf()).or_default())
}

fn by_lang(handlers: Vec<PolyHandler>) -> BTreeMap<PolyLang, Vec<PolyHandler>> {
    let mut grouped: BTreeMap<PolyLang, Vec<PolyHandler>> = BTreeMap::new();
    for handler in handlers {
        grouped.entry(handler.lang).or_default().push(handler);
    }
    for list in grouped.values_mut() {
        list.sort_by(|a, b| a.path.cmp(&b.path));
    }
    grouped
}
