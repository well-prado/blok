//! Persistent NDJSON workers for every language beyond Node.js/Bun/Python.
//!
//! A node handler is a file next to its contract (`nodes/v1/<node>/<node>.<ext>`). Scripted
//! languages (Ruby, PHP, Elixir, Dart) load handler files at runtime from an embedded bootstrap.
//! Compiled languages (Go, Rust, Swift, Java, Kotlin, C#) get a worker generated under
//! `.blok/build/<lang>/` that links every handler of that language; it is rebuilt only when a
//! handler or the shim changes (content hash). All of them speak the protocol in `local_worker`.

mod build;
mod coerce;
mod compiled;
mod jvm;
mod scripted;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{
    BlokError, NodeContract, RUNTIME_CSHARP, RUNTIME_DART, RUNTIME_ELIXIR, RUNTIME_GO,
    RUNTIME_JAVA, RUNTIME_KOTLIN, RUNTIME_PHP, RUNTIME_RUBY, RUNTIME_RUST, RUNTIME_SWIFT,
};

use blok_engine::{NodeContext, NodeHandler};
use serde_json::Value;
use tokio::sync::OnceCell;

use crate::local_worker::{LocalWorkerPool, WorkerLaunch};

/// A language served by a polyglot worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PolyLang {
    Ruby,
    Php,
    Elixir,
    Dart,
    Go,
    Rust,
    Swift,
    Java,
    Kotlin,
    CSharp,
}

impl PolyLang {
    pub const ALL: [Self; 10] = [
        Self::Ruby,
        Self::Php,
        Self::Elixir,
        Self::Dart,
        Self::Go,
        Self::Rust,
        Self::Swift,
        Self::Java,
        Self::Kotlin,
        Self::CSharp,
    ];

    pub const fn runtime_id(self) -> &'static str {
        match self {
            Self::Ruby => RUNTIME_RUBY,
            Self::Php => RUNTIME_PHP,
            Self::Elixir => RUNTIME_ELIXIR,
            Self::Dart => RUNTIME_DART,
            Self::Go => RUNTIME_GO,
            Self::Rust => RUNTIME_RUST,
            Self::Swift => RUNTIME_SWIFT,
            Self::Java => RUNTIME_JAVA,
            Self::Kotlin => RUNTIME_KOTLIN,
            Self::CSharp => RUNTIME_CSHARP,
        }
    }

    /// Handler file extensions, in lookup order.
    pub const fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Ruby => &["rb"],
            Self::Php => &["php"],
            Self::Elixir => &["ex", "exs"],
            Self::Dart => &["dart"],
            Self::Go => &["go"],
            Self::Rust => &["rs"],
            Self::Swift => &["swift"],
            Self::Java => &["java"],
            Self::Kotlin => &["kt"],
            Self::CSharp => &["cs"],
        }
    }

    /// Short lowercase name, used for build directories and messages.
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Ruby => "ruby",
            Self::Php => "php",
            Self::Elixir => "elixir",
            Self::Dart => "dart",
            Self::Go => "go",
            Self::Rust => "rust",
            Self::Swift => "swift",
            Self::Java => "java",
            Self::Kotlin => "kotlin",
            Self::CSharp => "csharp",
        }
    }
}

/// One discovered handler file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolyHandler {
    pub lang: PolyLang,
    pub node_id: String,
    pub path: PathBuf,
}

/// Finds a polyglot handler file next to `<stem>.contract.json`.
pub fn discover_poly_handler(contract_path: &Path) -> Option<(PolyLang, PathBuf)> {
    let file_name = contract_path.file_name()?.to_str()?;
    let stem = file_name.strip_suffix(".contract.json")?;
    let parent = contract_path.parent()?;
    PolyLang::ALL.iter().find_map(|lang| {
        lang.extensions().iter().find_map(|ext| {
            let candidate = parent.join(format!("{stem}.{ext}"));
            candidate.is_file().then_some((*lang, candidate))
        })
    })
}

/// Outcome of preparing the worker of one language: its launch, or the reason it cannot run
/// (missing toolchain, compile error), kept per language so one broken handler set never takes
/// the other languages down.
pub type PolyWorkers = BTreeMap<PolyLang, Result<Arc<WorkerLaunch>, BlokError>>;

type LaunchCell = OnceCell<Result<Arc<WorkerLaunch>, BlokError>>;

/// The polyglot workers of one project, prepared lazily: a language is built the first time one of
/// its nodes runs (or when [`PolyglotWorkers::warm_all`] is called), exactly once, even under
/// concurrent requests. `blokctl run` only pays for the languages it touches; `dev`/`serve` warm
/// everything in the background at boot.
#[derive(Debug)]
pub struct PolyglotWorkers {
    project_dir: PathBuf,
    handlers: BTreeMap<PolyLang, Vec<PolyHandler>>,
    launches: BTreeMap<PolyLang, LaunchCell>,
    pool: Arc<LocalWorkerPool>,
}

impl PolyglotWorkers {
    pub fn new(
        project_dir: impl Into<PathBuf>,
        handlers: Vec<PolyHandler>,
        pool: Arc<LocalWorkerPool>,
    ) -> Self {
        let mut by_lang: BTreeMap<PolyLang, Vec<PolyHandler>> = BTreeMap::new();
        for handler in handlers {
            by_lang.entry(handler.lang).or_default().push(handler);
        }
        for list in by_lang.values_mut() {
            list.sort_by(|a, b| a.path.cmp(&b.path));
        }
        let launches = by_lang
            .keys()
            .map(|lang| (*lang, OnceCell::new()))
            .collect();
        Self {
            project_dir: project_dir.into(),
            handlers: by_lang,
            launches,
            pool,
        }
    }

    pub fn languages(&self) -> impl Iterator<Item = PolyLang> + '_ {
        self.handlers.keys().copied()
    }

    /// The worker launch for `lang`, building it on first use.
    pub async fn launch(&self, lang: PolyLang) -> Result<Arc<WorkerLaunch>, BlokError> {
        let (Some(cell), Some(list)) = (self.launches.get(&lang), self.handlers.get(&lang)) else {
            return Err(build::error(
                lang,
                "invalid_handler",
                format!("This project has no {} handlers.", lang.slug()),
            ));
        };
        cell.get_or_init(|| async {
            let build_dir = self
                .project_dir
                .join(".blok")
                .join("build")
                .join(lang.slug());
            let refs: Vec<&PolyHandler> = list.iter().collect();
            prepare_lang(lang, &build_dir, &refs).await.map(Arc::new)
        })
        .await
        .clone()
    }

    /// Builds `lang` if needed and starts its first worker process, waiting until it answers, so
    /// no user request pays for the build, the interpreter boot or a first-launch OS check.
    pub async fn warm(&self, lang: PolyLang) -> Result<(), BlokError> {
        let launch = self.launch(lang).await?;
        self.pool.worker_for(&launch).await.prewarm().await
    }

    /// Prepares every language, one after another, and reports each outcome.
    pub async fn warm_all(&self) -> PolyWorkers {
        let mut out = BTreeMap::new();
        for lang in self.languages() {
            out.insert(lang, self.launch(lang).await);
        }
        out
    }
}

/// Prepares every language present in `handlers` right away (see [`PolyglotWorkers`]).
pub async fn prepare_poly_workers(project_dir: &Path, handlers: &[PolyHandler]) -> PolyWorkers {
    PolyglotWorkers::new(
        project_dir,
        handlers.to_vec(),
        Arc::new(LocalWorkerPool::new()),
    )
    .warm_all()
    .await
}

/// `NodeHandler` running a polyglot handler file on its language's persistent worker.
#[derive(Debug)]
pub struct PolyglotNodeHandler {
    contract: NodeContract,
    lang: PolyLang,
    path: PathBuf,
    workers: Arc<PolyglotWorkers>,
}

impl PolyglotNodeHandler {
    pub fn new(
        contract: NodeContract,
        handler: PolyHandler,
        workers: Arc<PolyglotWorkers>,
    ) -> Self {
        Self {
            contract,
            lang: handler.lang,
            path: handler.path,
            workers,
        }
    }
}

#[async_trait]
impl NodeHandler for PolyglotNodeHandler {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let launch = self.workers.launch(self.lang).await.map_err(|mut err| {
            err.node.clone_from(&self.contract.id);
            err
        })?;
        let worker = self.workers.pool.worker_for(&launch).await;
        let mut output = worker
            .execute(&self.contract.id, &self.path, &input, ctx)
            .await?;
        if self.lang == PolyLang::Php {
            coerce::php_empty_maps(&mut output, &self.contract.output);
        }
        Ok(output)
    }
}

async fn prepare_lang(
    lang: PolyLang,
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<WorkerLaunch, BlokError> {
    match lang {
        PolyLang::Ruby | PolyLang::Php | PolyLang::Elixir => scripted::launch(lang, handlers),
        PolyLang::Dart => scripted::dart(build_dir, handlers).await,
        PolyLang::Go => compiled::go(build_dir, handlers).await,
        PolyLang::Rust => compiled::rust(build_dir, handlers).await,
        PolyLang::Swift => compiled::swift(build_dir, handlers).await,
        PolyLang::CSharp => compiled::csharp(build_dir, handlers).await,
        PolyLang::Java => jvm::java(build_dir, handlers).await,
        PolyLang::Kotlin => jvm::kotlin(build_dir, handlers).await,
    }
}

/// Toolchain program for `name`, overridable with `BLOK_<NAME>_BIN` (e.g. `BLOK_RUBY_BIN`) when the
/// one on PATH is not the one to use (keg-only Homebrew Ruby, a specific JDK).
pub(crate) fn tool(name: &str) -> String {
    crate::probe::tool_binary(name)
}

/// Replaces the first `package ...` clause of a Go/Java/Kotlin source (or prepends one).
pub(crate) fn set_package(source: &str, clause: &str) -> String {
    let mut replaced = false;
    let mut out = String::with_capacity(source.len() + clause.len() + 1);
    for line in source.split_inclusive('\n') {
        if !replaced && line.trim_start().starts_with("package ") {
            out.push_str(clause);
            out.push('\n');
            replaced = true;
        } else {
            out.push_str(line);
        }
    }
    if replaced {
        out
    } else {
        format!("{clause}\n{source}")
    }
}
