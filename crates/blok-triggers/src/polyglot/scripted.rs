//! Interpreted polyglot workers: the bootstrap script is embedded and passed on the command line;
//! handler files are loaded (and cached) by path inside the long-lived worker process.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;

use super::build::{self, Job, Step, Tree};
use super::{PolyHandler, PolyLang, tool};
use crate::local_worker::WorkerLaunch;

const RUBY_WORKER: &str = include_str!("shims/ruby_worker.rb");
const PHP_WORKER: &str = include_str!("shims/php_worker.php");
const ELIXIR_WORKER: &str = include_str!("shims/elixir_worker.exs");
const DART_MAIN: &str = include_str!("shims/dart_main.dart");

/// Launch for a language whose worker needs no build step. Elixir also receives the handler
/// paths so every worker compiles them before it answers its first request.
pub(super) fn launch(lang: PolyLang, handlers: &[&PolyHandler]) -> Result<WorkerLaunch, BlokError> {
    if lang == PolyLang::Elixir {
        // A worker serves one request at a time; BEAM's default spinning schedulers burn CPU the
        // host and the other workers need (numbers in ADR 0019).
        let mut args: Vec<String> = [
            "--erl",
            "+sbwt none +sbwtdcpu none +sbwtdio none",
            "-e",
            ELIXIR_WORKER,
        ]
        .map(str::to_owned)
        .into();
        for handler in handlers {
            args.push(build::path_str(lang, &handler.path)?);
        }
        return Ok(WorkerLaunch::new(lang.runtime_id(), tool("elixir"), args));
    }
    Ok(match lang {
        PolyLang::Php => WorkerLaunch::new(
            lang.runtime_id(),
            tool("php"),
            ["-d", "display_errors=stderr", "-r", PHP_WORKER],
        ),
        _ => WorkerLaunch::new(lang.runtime_id(), tool("ruby"), ["-e", RUBY_WORKER]),
    })
}

/// Dart has no runtime `import` of a file path, so the worker is generated with one prefixed
/// import per handler and compiled ahead of time with `dart compile exe`.
pub(super) async fn dart(
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<WorkerLaunch, BlokError> {
    let lang = PolyLang::Dart;
    let mut imports = String::new();
    let mut registry = String::new();
    for (i, handler) in handlers.iter().enumerate() {
        let path = build::path_str(lang, &handler.path)?;
        let url = build::quoted_no_interp(&format!("file://{path}"));
        let _ = writeln!(imports, "import {url} as h{i};");
        let _ = writeln!(
            registry,
            "  {}: h{i}.execute,",
            build::quoted_no_interp(&path)
        );
    }
    let mut tree = Tree::default();
    tree.file(
        "main.dart",
        DART_MAIN
            .replace("//{{IMPORTS}}", &imports)
            .replace("//{{REGISTRY}}", &registry),
    );
    let job = Job {
        lang,
        build_dir,
        clean: &[],
        artifact: build_dir.join("worker"),
    };
    let steps = [Step::new(
        tool("dart"),
        ["compile", "exe", "main.dart", "-o", "worker"],
    )];
    job.ensure(&tree, handlers, &steps).await?;
    Ok(WorkerLaunch::new(
        lang.runtime_id(),
        job.path("worker")?,
        Vec::<String>::new(),
    ))
}
