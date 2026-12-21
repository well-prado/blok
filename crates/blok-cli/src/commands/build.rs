//! `blokctl build [--lang go,java] [--out <dir>]` — compiles the polyglot workers into
//! `.blok/build/<lang>/` without serving (ADR 0019), so a container image can ship them prebuilt
//! and run them without the compilers. The `blokctl deploy init` Dockerfile runs it once per
//! language in its build stages.

use std::collections::BTreeSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

use blok_domain::BlokError;
use blok_triggers::{PolyLang, PolyglotWorkers, poly_build_dir};

use crate::commands::engine_loader::{discover_polyglot_handlers, polyglot_failure};
use crate::project::{BlokProjectConfig, cli_io};

const REMEDIATION: &str = "Fix the handler, install the toolchain or run `blokctl deps lock`, as named above, then re-run `blokctl build`.";

/// Builds the worker of every polyglot language with handlers (or only `langs`) and, with `out`,
/// copies what each worker needs at run time to `<out>/.blok/build/<lang>/`. Fails, naming the
/// language, if any worker does not build.
pub async fn cmd_build(
    project_dir: &Path,
    langs: &[String],
    out: Option<&Path>,
) -> Result<String, BlokError> {
    let project = BlokProjectConfig::load(project_dir)?;
    let wanted = parse_langs(langs)?;
    let handlers = discover_polyglot_handlers(project_dir, &project)?
        .into_iter()
        .filter(|handler| wanted.is_empty() || wanted.contains(&handler.lang))
        .collect();
    let workers = PolyglotWorkers::new(project_dir, handlers);
    let built = workers.languages();
    let mut report = String::new();
    let mut failures = Vec::new();
    for lang in &built {
        let started = Instant::now();
        eprintln!("blok: building the {} worker", lang.runtime_id());
        match workers.launch(*lang).await {
            Ok(_) if !builds(project_dir, *lang) => {
                let _ = writeln!(
                    report,
                    "  ✓ {} (interpreted, no build step)",
                    lang.runtime_id()
                );
            }
            Ok(_) => {
                let _ = writeln!(
                    report,
                    "  ✓ {} -> .blok/build/{} ({} ms)",
                    lang.runtime_id(),
                    lang.slug(),
                    started.elapsed().as_millis()
                );
            }
            Err(err) => failures.push((*lang, err)),
        }
    }
    if let Some(err) = polyglot_failure(failures, "cli.build", REMEDIATION) {
        return Err(err);
    }
    for lang in wanted.iter().filter(|lang| !built.contains(lang)) {
        let _ = writeln!(
            report,
            "  - {}: no handlers, nothing to build",
            lang.runtime_id()
        );
    }
    if let Some(out) = out {
        export_prebuilt(project_dir, &built, out)?;
        let _ = writeln!(report, "Run-time files copied to {}", out.display());
    }
    let header = if report.is_empty() {
        "No polyglot handlers in this project; nothing to build.\n"
    } else {
        "Polyglot workers:\n"
    };
    Ok(format!("{header}{report}"))
}

/// Whether `lang` built something: a compiled worker, or Ruby/PHP packages (ADR 0042).
fn builds(project_dir: &Path, lang: PolyLang) -> bool {
    match lang {
        PolyLang::Ruby | PolyLang::Php | PolyLang::Elixir => lang
            .runtime_files()
            .first()
            .is_some_and(|stamp| poly_build_dir(project_dir, lang).join(stamp).is_file()),
        _ => !lang.runtime_files().is_empty(),
    }
}

fn parse_langs(raw: &[String]) -> Result<BTreeSet<PolyLang>, BlokError> {
    raw.iter()
        .filter(|name| !name.trim().is_empty())
        .map(|name| {
            PolyLang::parse(name).ok_or_else(|| {
                let known: Vec<&str> = PolyLang::ALL.iter().map(|lang| lang.slug()).collect();
                BlokError::invalid_input(
                    format!(
                        "Unknown --lang \"{name}\". Expected one of: {}.",
                        known.join(", ")
                    ),
                    "cli.build",
                )
            })
        })
        .collect()
}

/// Copies the run-time files of each built worker to `<out>/.blok/build/<lang>/`, mirroring the
/// project, so an image stage can `COPY` `<out>` onto the project root. `out` is created even when
/// there is nothing to copy, so that `COPY` never fails.
fn export_prebuilt(project_dir: &Path, langs: &[PolyLang], out: &Path) -> Result<(), BlokError> {
    std::fs::create_dir_all(out).map_err(|e| cli_io("create the --out directory", &e))?;
    let same_dir = match (
        std::fs::canonicalize(project_dir),
        std::fs::canonicalize(out),
    ) {
        (Ok(project), Ok(out)) => project == out,
        _ => false,
    };
    if same_dir {
        return Ok(());
    }
    for lang in langs {
        let from = poly_build_dir(project_dir, *lang);
        let to = poly_build_dir(out, *lang);
        if !has_build(project_dir, *lang) {
            continue;
        }
        for (src, dst) in worker_roots(*lang, &from, &to)? {
            for rel in lang.runtime_files() {
                if src.join(rel).exists() || !lang.may_lack(rel) {
                    copy_tree(&src.join(rel), &dst.join(rel))?;
                }
            }
        }
    }
    Ok(())
}

/// Whether `lang` built something to export: Elixir builds only with Hex packages (ADR 0042).
fn has_build(project_dir: &Path, lang: PolyLang) -> bool {
    lang.builds_without_packages()
        || poly_build_dir(project_dir, lang)
            .join(".blok-hash")
            .is_file()
}

/// The directories holding a built worker: the language's build dir itself, or each finished
/// `gen-*` generation in it for languages that build into content-addressed generations. A
/// fresh build (the image's build stage) has exactly one.
fn worker_roots(
    lang: PolyLang,
    from: &Path,
    to: &Path,
) -> Result<Vec<(PathBuf, PathBuf)>, BlokError> {
    if !lang.generational() {
        return Ok(vec![(from.to_path_buf(), to.to_path_buf())]);
    }
    let what = format!("list {}", from.display());
    let mut roots = Vec::new();
    for entry in std::fs::read_dir(from).map_err(|e| cli_io(&what, &e))? {
        let entry = entry.map_err(|e| cli_io(&what, &e))?;
        let name = entry.file_name();
        let path = entry.path();
        if name.to_string_lossy().starts_with("gen-") && path.join(".blok-hash").is_file() {
            roots.push((path, to.join(name)));
        }
    }
    roots.sort();
    Ok(roots)
}

/// Copies a file, or a directory recursively, following symlinks (`SwiftPM`'s `.build/release`
/// is one) and keeping file permissions.
fn copy_tree(from: &Path, to: &Path) -> Result<(), BlokError> {
    let what = format!("copy {}", from.display());
    let meta = std::fs::metadata(from).map_err(|e| cli_io(&what, &e))?;
    if meta.is_dir() {
        std::fs::create_dir_all(to).map_err(|e| cli_io(&what, &e))?;
        for entry in std::fs::read_dir(from).map_err(|e| cli_io(&what, &e))? {
            let entry = entry.map_err(|e| cli_io(&what, &e))?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        return Ok(());
    }
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent).map_err(|e| cli_io(&what, &e))?;
    }
    std::fs::copy(from, to)
        .map(|_| ())
        .map_err(|e| cli_io(&what, &e))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("blok-build-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("blok.json"),
            r#"{"name":"demo","version":"0.1.0"}"#,
        )
        .unwrap();
        dir
    }

    fn write_node(dir: &Path, name: &str, ext: &str, source: &str) {
        let node_dir = dir.join("nodes/v1").join(name);
        std::fs::create_dir_all(&node_dir).unwrap();
        let contract = format!(
            r#"{{"id":"demo/{name}@1","input":{{"type":"object"}},"output":{{"type":"object","additionalProperties":false}}}}"#
        );
        std::fs::write(node_dir.join(format!("{name}.contract.json")), contract).unwrap();
        std::fs::write(node_dir.join(format!("{name}.{ext}")), source).unwrap();
    }

    #[test]
    fn langs_accept_slugs_and_runtime_ids_and_reject_unknown_names() {
        let parsed = parse_langs(&["go".into(), "runtime.java".into(), String::new()]).unwrap();
        assert_eq!(
            parsed.into_iter().collect::<Vec<_>>(),
            vec![PolyLang::Go, PolyLang::Java]
        );
        let err = parse_langs(&["cobol".into()]).unwrap_err();
        assert_eq!(err.code, "invalid_input");
        assert!(err.message.contains("cobol") && err.message.contains("kotlin"));
    }

    #[tokio::test]
    async fn a_project_without_polyglot_handlers_builds_nothing_and_still_creates_out() {
        let dir = project("empty");
        let out = dir.join("dist");
        let report = cmd_build(&dir, &["go".into()], Some(&out)).await.unwrap();
        assert!(report.contains("runtime.go: no handlers"), "{report}");
        assert!(out.is_dir());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn a_handler_that_cannot_build_fails_naming_its_language() {
        let dir = project("broken");
        // No class declaration: the Java worker refuses it before ever calling `javac`.
        write_node(&dir, "greet", "java", "interface Greet {}\n");
        write_node(&dir, "hello", "rb", "def execute(input, ctx) = {}\n");
        let err = cmd_build(&dir, &[], None).await.unwrap_err();
        assert_eq!(err.code, "invalid_handler");
        assert!(
            err.message.starts_with("runtime.java [invalid_handler]"),
            "{}",
            err.message
        );
        assert!(!err.message.contains("runtime.ruby"), "{}", err.message);
        // Ruby alone has nothing to compile.
        let report = cmd_build(&dir, &["ruby".into()], None).await.unwrap();
        assert!(report.contains("runtime.ruby (interpreted"), "{report}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn export_copies_only_the_run_time_files_of_a_prebuilt_worker() {
        let dir = project("export");
        let root = poly_build_dir(&dir, PolyLang::Java);
        // Java builds into content-addressed generations; an unfinished one has no fingerprint.
        let build = root.join("gen-abc");
        std::fs::create_dir_all(root.join("gen-unfinished/classes")).unwrap();
        std::fs::create_dir_all(build.join("classes/h0")).unwrap();
        std::fs::create_dir_all(build.join("src/h0")).unwrap();
        std::fs::create_dir_all(build.join("deps")).unwrap();
        for (rel, body) in [
            (".blok-hash", "abc"),
            ("registry.tsv", "x\th0.Greet\n"),
            ("classes/BlokWorker.class", "cafe"),
            ("classes/h0/Greet.class", "babe"),
            ("src/h0/Greet.java", "class Greet {}"),
            ("deps/org.example_lib-1.0.jar", "PK"),
        ] {
            std::fs::write(build.join(rel), body).unwrap();
        }
        let out = dir.join("dist");
        export_prebuilt(&dir, &[PolyLang::Java], &out).unwrap();
        let copied = poly_build_dir(&out, PolyLang::Java).join("gen-abc");
        assert!(
            !poly_build_dir(&out, PolyLang::Java)
                .join("gen-unfinished")
                .exists(),
            "an unfinished generation is not a worker"
        );
        assert_eq!(
            std::fs::read_to_string(copied.join(".blok-hash")).unwrap(),
            "abc"
        );
        assert!(copied.join("registry.tsv").is_file());
        assert!(copied.join("classes/h0/Greet.class").is_file());
        assert!(
            copied.join("deps/org.example_lib-1.0.jar").is_file(),
            "the locked jars (ADR 0042) go beside the classes"
        );
        assert!(
            !copied.join("src").exists(),
            "build sources are not run-time files"
        );
        // Exporting onto the project itself is a no-op, never a self-truncating copy.
        export_prebuilt(&dir, &[PolyLang::Java], &dir).unwrap();
        assert_eq!(
            std::fs::read_to_string(build.join(".blok-hash")).unwrap(),
            "abc"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_jvm_worker_without_packages_is_exported_without_its_jars() {
        for (lang, files) in [
            (PolyLang::Java, &["classes/BlokWorker.class"][..]),
            (
                PolyLang::Kotlin,
                &["classes/BlokWorker.class", "handlers.jar"][..],
            ),
        ] {
            let dir = project(&format!("no-jars-{}", lang.slug()));
            let build = poly_build_dir(&dir, lang).join("gen-abc");
            std::fs::create_dir_all(build.join("classes")).unwrap();
            for rel in [".blok-hash", "registry.tsv"].iter().chain(files) {
                std::fs::write(build.join(rel), "x").unwrap();
            }
            let out = dir.join("dist");
            export_prebuilt(&dir, &[lang], &out).unwrap();
            let copied = poly_build_dir(&out, lang).join("gen-abc");
            assert!(copied.join("classes/BlokWorker.class").is_file());
            assert!(!copied.join("deps").exists());
            // Anything else missing is still an error, never an image that cannot start.
            std::fs::remove_file(build.join("registry.tsv")).unwrap();
            assert!(export_prebuilt(&dir, &[lang], &out).is_err());
            let _ = std::fs::remove_dir_all(&dir);
        }
    }
}
