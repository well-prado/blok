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
pub mod deps;
mod jvm;
mod parts;
mod scripted;
mod types;
mod workers;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{
    BlokError, NodeContract, NodeTypes, RUNTIME_CSHARP, RUNTIME_DART, RUNTIME_ELIXIR, RUNTIME_GO,
    RUNTIME_JAVA, RUNTIME_KOTLIN, RUNTIME_PHP, RUNTIME_RUBY, RUNTIME_RUST, RUNTIME_SWIFT,
};

use blok_engine::{NodeContext, NodeHandler};
use serde_json::Value;

use crate::local_worker::WorkerLaunch;
pub use types::{type_files, types_dir_name};
pub use workers::PolyglotWorkers;

/// Where `cargo` leaves the Rust worker, and `SwiftPM` the Swift one, in their build directory.
const RUST_WORKER: &str = if cfg!(windows) {
    "target/release/worker.exe"
} else {
    "target/release/worker"
};
const SWIFT_WORKER: &str = if cfg!(windows) {
    ".build/release/BlokWorker.exe"
} else {
    ".build/release/BlokWorker"
};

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

    /// The language named by its slug (`go`) or runtime id (`runtime.go`).
    pub fn parse(raw: &str) -> Option<Self> {
        let raw = raw.trim();
        Self::ALL
            .into_iter()
            .find(|lang| lang.slug() == raw || lang.runtime_id() == raw)
    }

    /// Whether each build goes to its own content-addressed `gen-<fingerprint>/` subdirectory of
    /// `.blok/build/<slug>/` (the JVM reads classes while it runs, so a rebuild never touches the
    /// files running workers use).
    pub const fn generational(self) -> bool {
        matches!(self, Self::Java | Self::Kotlin)
    }

    /// Paths that a prebuilt worker needs at run time, relative to `.blok/build/<slug>/` (or to
    /// each `gen-*` generation in it, see [`Self::generational`]): the build fingerprint and
    /// everything its launch reads. Copying only these into a container keeps the worker fresh
    /// there without the toolchain. Empty for languages with no build step.
    pub const fn runtime_files(self) -> &'static [&'static str] {
        match self {
            // Only with Hex packages declared (ADR 0042); see [`Self::builds_without_packages`].
            Self::Elixir => &[
                build::HASH_FILE,
                "deps.json",
                "mix.lock",
                "archives",
                deps::elixir::INSTALL_DIR,
            ],
            // Present only when the handlers declare packages (ADR 0042).
            Self::Ruby => &[
                build::HASH_FILE,
                "Gemfile",
                "Gemfile.lock",
                ".bundle",
                "vendor",
            ],
            Self::Php => &[build::HASH_FILE, "composer.json", "composer.lock", "vendor"],
            Self::Go | Self::Dart => &[build::HASH_FILE, "worker"],
            Self::Rust => &[build::HASH_FILE, RUST_WORKER],
            Self::Swift => &[build::HASH_FILE, SWIFT_WORKER],
            Self::CSharp => &[build::HASH_FILE, "BlokWorker.csproj", "out"],
            Self::Java => &[
                build::HASH_FILE,
                "registry.tsv",
                "classes",
                deps::jvm::DEPS_DIR,
            ],
            Self::Kotlin => &[
                build::HASH_FILE,
                "registry.tsv",
                "classes",
                "handlers.jar",
                deps::jvm::DEPS_DIR,
            ],
        }
    }

    /// Whether a built worker may lack `rel`, one of its [`Self::runtime_files`], because its
    /// handlers declare no packages (ADR 0042).
    pub fn may_lack(self, rel: &str) -> bool {
        match self {
            Self::Ruby | Self::Php => true,
            Self::Java | Self::Kotlin => rel == deps::jvm::DEPS_DIR,
            _ => false,
        }
    }

    /// Whether a built worker always has its [`Self::runtime_files`]. Elixir builds only when its
    /// handlers declare packages; without them its build dir holds no fingerprint and nothing is
    /// exported.
    pub const fn builds_without_packages(self) -> bool {
        !matches!(self, Self::Elixir)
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

/// Where the worker of `lang` is built for the project at `project_dir`: `.blok/build/<slug>/`.
pub fn poly_build_dir(project_dir: &Path, lang: PolyLang) -> PathBuf {
    project_dir.join(".blok").join("build").join(lang.slug())
}

/// Where a project's polyglot workers are built and how they start, when not natively in
/// `.blok/build/<slug>/`: `blokctl dev --vm` builds them for Linux and runs them in its VM (ADR 0026).
pub trait PolyglotHost: std::fmt::Debug + Send + Sync {
    /// The folder `lang`'s worker is built in, instead of [`poly_build_dir`].
    fn build_dir(&self, project_dir: &Path, lang: PolyLang) -> PathBuf;
    /// `launch`, as this host starts it.
    fn launch(&self, lang: PolyLang, launch: WorkerLaunch) -> WorkerLaunch;
}

/// One discovered handler file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolyHandler {
    pub lang: PolyLang,
    pub node_id: String,
    pub path: PathBuf,
    /// The contract's types: a compiled language builds them beside the handler (BLOK-91).
    pub types: Option<Arc<NodeTypes>>,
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

/// Prepares every language present in `handlers` right away (see [`PolyglotWorkers`]).
pub async fn prepare_poly_workers(project_dir: &Path, handlers: &[PolyHandler]) -> PolyWorkers {
    PolyglotWorkers::new(project_dir, handlers.to_vec())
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
        let mut output = self
            .workers
            .execute(self.lang, &self.contract.id, &self.path, &input, ctx)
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
        PolyLang::Ruby | PolyLang::Php => scripted::with_packages(lang, build_dir, handlers).await,
        PolyLang::Elixir => scripted::elixir(build_dir, handlers).await,
        PolyLang::Dart => scripted::dart(build_dir, handlers).await,
        PolyLang::Go => compiled::go(build_dir, handlers).await,
        PolyLang::Rust => compiled::rust(build_dir, handlers).await,
        PolyLang::Swift => compiled::swift(build_dir, handlers).await,
        PolyLang::CSharp => compiled::csharp(build_dir, handlers).await,
        PolyLang::Java => jvm::java(build_dir, handlers).await,
        PolyLang::Kotlin => jvm::kotlin(build_dir, handlers).await,
    }
}

/// The generated sources a language's resolver reads, written before `blokctl deps lock` resolves
/// (Go's `go mod tidy` keeps only the modules the handlers import). `None` for the others.
fn resolve_sources(
    lang: PolyLang,
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<Option<build::Tree>, BlokError> {
    match lang {
        PolyLang::Go => compiled::go_tree(build_dir, handlers).map(Some),
        _ => Ok(None),
    }
}

/// Names the languages whose polyglot tests must run: `all`, or a comma list of slugs
/// (`go,java,ruby`). A test that would skip a named language (toolchain missing, compiled workers
/// not enabled) fails instead, so a CI job cannot pass without running it.
pub const POLYGLOT_REQUIRE_ENV: &str = "BLOK_POLYGLOT_REQUIRE";

/// Whether [`POLYGLOT_REQUIRE_ENV`] names the language with this slug (or says `all`).
pub fn polyglot_required(slug: &str) -> bool {
    std::env::var(POLYGLOT_REQUIRE_ENV).is_ok_and(|list| {
        list.split(',')
            .map(str::trim)
            .any(|entry| entry == "all" || entry == slug)
    })
}

/// Toolchain program for `name`, overridable with `BLOK_<NAME>_BIN` (e.g. `BLOK_RUBY_BIN`) when the
/// one on PATH is not the one to use (keg-only Homebrew Ruby, a specific JDK).
pub(crate) fn tool(name: &str) -> String {
    crate::probe::tool_binary(name)
}

/// Replaces the first `package ...` clause of a Go/Java/Kotlin source, or puts one before the first
/// line, on that line: a compiler then counts the lines of the user's file.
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
        format!("{}; {source}", clause.trim_end_matches(';'))
    }
}
