//! Interpreted polyglot workers: the bootstrap script is embedded and passed on the command line;
//! handler files are loaded (and cached) by path inside the long-lived worker process.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;

use super::build::{self, Job, Step, Tree};
use super::deps::{self, BuildDeps, dart as dart_deps};
use super::{PolyHandler, PolyLang, tool};
use crate::local_worker::WorkerLaunch;

const RUBY_WORKER: &str = include_str!("shims/ruby_worker.rb");
const PHP_WORKER: &str = include_str!("shims/php_worker.php");
const ELIXIR_WORKER: &str = include_str!("shims/elixir_worker.exs");
const DART_MAIN: &str = include_str!("shims/dart_main.dart");
/// `package:blok/blok.dart`, which handlers import: `sql`, `sqlBatch`, `Ctx`, `BlokError`.
pub(crate) const DART_BLOK: &str = include_str!("shims/dart_blok.dart");
/// Resolves `package:blok` for the worker and every handler it imports.
const DART_PACKAGES: &str = r#"{"configVersion":2,"packages":[{"name":"blok","rootUri":"../blok","packageUri":"lib/","languageVersion":"3.0"}]}"#;

/// Launch for a language whose worker needs no build step. Elixir also receives the handler
/// paths so every worker compiles them before it answers its first request.
pub(super) fn launch(lang: PolyLang, handlers: &[&PolyHandler]) -> Result<WorkerLaunch, BlokError> {
    if lang == PolyLang::Elixir {
        // BEAM's default spinning schedulers burn CPU the host and the other workers need (numbers
        // in ADR 0019); a worker runs each request in its own process (ADR 0025).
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
    let deps = deps::for_build(lang, build_dir, handlers).await?;
    let mut tree = Tree::default();
    tree.file("blok/lib/blok.dart", DART_BLOK);
    write_dart_types(build_dir, handlers, &mut tree)?;
    for handler in handlers {
        // `dart compile` names a handler by its path from the build dir: point it at the user's file.
        if let Some(rel) = relative(build_dir, &handler.path) {
            tree.origins.push((rel, handler.path.clone()));
        }
    }
    tree.file(
        "main.dart",
        DART_MAIN
            .replace("//{{IMPORTS}}", &imports)
            .replace("//{{REGISTRY}}", &registry),
    );
    let mut steps = dart_deps_steps(build_dir, deps.as_ref(), &mut tree);
    steps.push(Step::new(
        tool("dart"),
        ["compile", "exe", "main.dart", "-o", "worker"],
    ));
    let job = Job {
        lang,
        build_dir,
        clean: &[],
        artifact: build_dir.join("worker"),
    };
    job.ensure(&tree, handlers, &steps).await?;
    Ok(WorkerLaunch::new(
        lang.runtime_id(),
        job.path("worker")?,
        Vec::<String>::new(),
    ))
}

/// Without packages the worker resolves `package:blok` from a written package config, with no
/// `pub` run at all; with packages (ADR 0042) a `pubspec.yaml` lists them beside `blok`, and
/// `dart pub get --enforce-lockfile` installs them from `locks/dart/pubspec.lock`.
fn dart_deps_steps(build_dir: &Path, deps: Option<&BuildDeps>, tree: &mut Tree) -> Vec<Step> {
    let Some(deps) = deps else {
        for stale in [dart_deps::PUBSPEC, dart_deps::LOCK] {
            let _ = std::fs::remove_file(build_dir.join(stale));
        }
        tree.file(".dart_tool/package_config.json", DART_PACKAGES);
        return Vec::new();
    };
    tree.file("blok/pubspec.yaml", dart_deps::BLOK_PUBSPEC);
    tree.file(dart_deps::PUBSPEC, dart_deps::pubspec(&deps.wanted));
    for (name, text) in &deps.locks {
        tree.file(name.clone(), text.clone());
    }
    vec![
        Step::new(tool("dart"), dart_deps::GET_LOCKED.iter().copied())
            .env(dart_deps::env())
            .hint(deps.relock_hint()),
    ]
}

/// Each handler's types go to `.blok/types/dart/<node>/types.dart`, which the handler imports by
/// its relative path; the tree holds a copy so a contract change rebuilds the worker.
fn write_dart_types(
    build_dir: &Path,
    handlers: &[&PolyHandler],
    tree: &mut Tree,
) -> Result<(), BlokError> {
    let lang = PolyLang::Dart;
    let Some(dot_blok) = build_dir.parent().and_then(Path::parent) else {
        return Ok(());
    };
    for handler in handlers {
        let Some(types) = handler.types.as_deref() else {
            continue;
        };
        let dir = super::types_dir_name(&types.id);
        for (name, text) in super::type_files(lang, types, None) {
            let dest = dot_blok.join("types/dart").join(&dir).join(&name);
            let written = dest
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&dest, &text));
            written.map_err(|e| {
                build::error(
                    lang,
                    "node_build_failed",
                    format!("write {}: {e}", dest.display()),
                )
            })?;
            tree.file(format!("types/{dir}/{name}"), text);
        }
    }
    Ok(())
}

/// `to` as a path relative to the directory `from` (`../../../nodes/v1/x/x.dart`).
fn relative(from: &Path, to: &Path) -> Option<String> {
    let from: Vec<_> = from.components().collect();
    let to_parts: Vec<_> = to.components().collect();
    let common = from
        .iter()
        .zip(&to_parts)
        .take_while(|(a, b)| a == b)
        .count();
    if common == 0 {
        return None;
    }
    let ups = std::iter::repeat_n("..".to_owned(), from.len() - common);
    let downs = to_parts
        .get(common..)?
        .iter()
        .map(|c| c.as_os_str().to_string_lossy().into_owned());
    Some(ups.chain(downs).collect::<Vec<_>>().join("/"))
}

#[cfg(test)]
mod tests {
    use super::relative;
    use std::path::Path;

    #[test]
    fn a_handler_is_named_from_the_build_dir() {
        assert_eq!(
            relative(
                Path::new("/p/.blok/build/dart"),
                Path::new("/p/nodes/v1/x/x.dart")
            )
            .as_deref(),
            Some("../../../nodes/v1/x/x.dart")
        );
    }
}
