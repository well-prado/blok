//! JVM polyglot workers. Java and Kotlin handlers are compiled into per-handler packages; one Java
//! bootstrap loads each handler's static `execute(input, ctx)` by reflection from `registry.tsv`.
//! The JVM reads classes while it runs, so each build gets its own content-addressed directory and
//! a failed rebuild never touches the one the running workers use.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;

use super::build::{self, Job, Step, Tree, path_str, read_handler};
use super::deps::jvm::{self as jvm_deps, DEPS_DIR, JARS_LOCK, Jar};
use super::{PolyHandler, PolyLang, deps, set_package, tool, types};
use crate::local_worker::WorkerLaunch;

const JVM_WORKER: &str = include_str!("shims/BlokWorker.java");
/// The `blok` package handlers import: `Blok.sql`, `Blok.sqlBatch`, `Blok.ctx`, `BlokError`.
const JVM_BLOK: [(&str, &str); 2] = [
    ("lib/blok/Blok.java", include_str!("shims/Blok.java")),
    (
        "lib/blok/BlokError.java",
        include_str!("shims/BlokError.java"),
    ),
];
/// Bytecode level of the bootstrap, so a newer `javac` still runs on the `java` found on PATH.
const JAVA_RELEASE: &str = "17";

pub(super) async fn java(
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<WorkerLaunch, BlokError> {
    let lang = PolyLang::Java;
    let mut tree = Tree::default();
    let mut registry = String::new();
    let jars = locked_jars(lang, build_dir, &mut tree)?;
    let mut javac_args = compile_classpath(&jars);
    javac_args.extend(
        [
            "-encoding",
            "UTF-8",
            "--release",
            JAVA_RELEASE,
            "-d",
            "classes",
        ]
        .map(String::from),
    );
    javac_args.push("BlokWorker.java".to_owned());
    javac_args.extend(JVM_BLOK.map(|(path, _)| path.to_owned()));
    for (i, handler) in handlers.iter().enumerate() {
        let package = java_handler(&mut tree, &mut javac_args, i, handler)?;
        let _ = writeln!(
            registry,
            "{}\t{package}.BlokEntry",
            path_str(lang, &handler.path)?
        );
    }
    jvm_files(&mut tree, registry);
    let gen_dir = build::generation_dir(lang, build_dir, &tree, handlers)?;
    let job = Job {
        lang,
        build_dir: &gen_dir,
        clean: &["src", "classes"],
        artifact: gen_dir.join("classes/BlokWorker.class"),
    };
    install_jars(lang, &gen_dir, &jars).await?;
    let steps = [Step::new(tool("javac"), javac_args)];
    job.ensure(&tree, handlers, &steps).await?;
    build::prune_generations(build_dir, &gen_dir);
    jvm_launch(&job, &[job.path("classes")?], &jars)
}

/// Adds handler `i` to the tree with its generated types and entry (`h<i>.BlokEntry`, which runs
/// its `execute`, typed or on maps); answers its package.
fn java_handler(
    tree: &mut Tree,
    javac_args: &mut Vec<String>,
    i: usize,
    handler: &PolyHandler,
) -> Result<String, BlokError> {
    let lang = PolyLang::Java;
    let source = read_handler(handler)?;
    let class = java_class_name(&source).ok_or_else(|| {
        build::error(
            lang,
            "invalid_handler",
            format!(
                "{} must declare a class with `static Object execute(Map<String, Object> input, Map<String, Object> ctx)`",
                handler.path.display()
            ),
        )
    })?;
    let package = format!("h{i}");
    let typed = types::for_build(handler, &source);
    let mut generated = typed.map_or_else(Vec::new, |t| types::type_files(lang, t, Some(&package)));
    generated.push((
        "BlokEntry.java".to_owned(),
        types::java_entry(&package, &class, typed.is_some()),
    ));
    for (name, text) in generated {
        let rel = format!("src/{package}/{name}");
        tree.file(rel.clone(), text);
        javac_args.push(rel);
    }
    let rel = format!("src/{package}/{class}.java");
    tree.handler_copy(
        rel.clone(),
        set_package(&source, &format!("package {package};")),
        &handler.path,
    );
    javac_args.push(rel);
    Ok(package)
}

/// Kotlin handlers are top-level `fun execute(input, ctx)` files; `src/h<i>/handler.kt` compiles to
/// the facade class `h<i>.HandlerKt`.
pub(super) async fn kotlin(
    build_dir: &Path,
    handlers: &[&PolyHandler],
) -> Result<WorkerLaunch, BlokError> {
    let lang = PolyLang::Kotlin;
    let mut tree = Tree::default();
    let mut registry = String::new();
    let jars = locked_jars(lang, build_dir, &mut tree)?;
    for (i, handler) in handlers.iter().enumerate() {
        let source = read_handler(handler)?;
        if let Some(types) = types::for_build(handler, &source) {
            for (name, text) in types::type_files(lang, types, Some(&format!("h{i}"))) {
                tree.file(format!("src/h{i}/{name}"), text);
            }
        }
        let source = set_package(&source, &format!("package h{i}"));
        tree.handler_copy(format!("src/h{i}/handler.kt"), source, &handler.path);
        let _ = writeln!(
            registry,
            "{}\th{i}.HandlerKt",
            path_str(lang, &handler.path)?
        );
    }
    jvm_files(&mut tree, registry);
    let gen_dir = build::generation_dir(lang, build_dir, &tree, handlers)?;
    let job = Job {
        lang,
        build_dir: &gen_dir,
        clean: &["src", "classes"],
        artifact: gen_dir.join("classes/BlokWorker.class"),
    };
    install_jars(lang, &gen_dir, &jars).await?;
    // The `blok` sources are read for the handlers' references; javac compiles them.
    let mut kotlinc_args = compile_classpath(&jars);
    kotlinc_args.extend(
        [
            "src",
            "lib",
            "-include-runtime",
            "-nowarn",
            "-d",
            "handlers.jar",
        ]
        .map(String::from),
    );
    let steps = [
        Step::new(tool("kotlinc"), kotlinc_args),
        Step::new(
            tool("javac"),
            [
                "-encoding",
                "UTF-8",
                "--release",
                JAVA_RELEASE,
                "-d",
                "classes",
                "BlokWorker.java",
                JVM_BLOK[0].0,
                JVM_BLOK[1].0,
            ],
        ),
    ];
    job.ensure(&tree, handlers, &steps).await?;
    build::prune_generations(build_dir, &gen_dir);
    let own = [job.path("classes")?, job.path("handlers.jar")?];
    jvm_launch(&job, &own, &jars)
}

/// The jars of the project's `locks/jvm/jars.lock` (ADR 0042), empty when it locks none. The
/// lock enters the build tree, so its bytes are part of the build fingerprint.
fn locked_jars(lang: PolyLang, build_dir: &Path, tree: &mut Tree) -> Result<Vec<Jar>, BlokError> {
    // `build_dir` is `<project>/.blok/build/<slug>`.
    let Some(project) = build_dir.ancestors().nth(3) else {
        return Ok(Vec::new());
    };
    let Ok(text) = std::fs::read_to_string(deps::locks_dir(project, lang).join(JARS_LOCK)) else {
        return Ok(Vec::new());
    };
    let jars = jvm_deps::parse_lock(&text)
        .map_err(|e| build::error(lang, "node_build_failed", format!("locks/jvm/{e}")))?;
    tree.file(JARS_LOCK, text);
    Ok(jars)
}

/// `-cp deps/a.jar:deps/b.jar` for javac and kotlinc, nothing without locked jars.
fn compile_classpath(jars: &[Jar]) -> Vec<String> {
    if jars.is_empty() {
        return Vec::new();
    }
    vec!["-cp".to_owned(), jvm_deps::classpath(jars).join(":")]
}

/// Puts the locked jars in `<gen_dir>/deps/`, fetching only when one is missing (a generation is
/// keyed by the lock, and each jar is checked against its SHA-256 before it lands there).
async fn install_jars(lang: PolyLang, gen_dir: &Path, jars: &[Jar]) -> Result<(), BlokError> {
    let deps_dir = gen_dir.join(DEPS_DIR);
    if jars
        .iter()
        .all(|jar| deps_dir.join(jar.file_name()).is_file())
    {
        return std::fs::create_dir_all(&deps_dir).map_err(|e| {
            build::error(
                lang,
                "node_build_failed",
                format!("create {}: {e}", deps_dir.display()),
            )
        });
    }
    let (dir, list) = (gen_dir.to_path_buf(), jars.to_vec());
    tokio::task::spawn_blocking(move || jvm_deps::install_jars(&dir, &list))
        .await
        .map_err(|e| build::error(lang, "node_build_failed", e.to_string()))?
        .map_err(|e| {
            build::error(
                lang,
                "node_build_failed",
                format!("Installing the jars of locks/jvm/{JARS_LOCK} failed: {e}"),
            )
        })
}

/// The bootstrap, the `blok` package and the registry, the same for Java and Kotlin.
fn jvm_files(tree: &mut Tree, registry: String) {
    tree.file("BlokWorker.java", JVM_WORKER);
    for (path, source) in JVM_BLOK {
        tree.file(path, source);
    }
    tree.file("registry.tsv", registry);
}

fn jvm_launch(job: &Job<'_>, own: &[String], jars: &[Jar]) -> Result<WorkerLaunch, BlokError> {
    let mut entries = own.to_vec();
    for rel in jvm_deps::classpath(jars) {
        entries.push(job.path(&rel)?);
    }
    let classpath = entries.join(":");
    Ok(WorkerLaunch::new(
        job.lang.runtime_id(),
        tool("java"),
        [
            "-XX:+UseSerialGC".to_owned(),
            "-cp".to_owned(),
            classpath,
            "BlokWorker".to_owned(),
            job.path("registry.tsv")?,
        ],
    ))
}

/// Name of the first top-level class declared in a Java source (modifiers and annotations skipped).
fn java_class_name(source: &str) -> Option<String> {
    const MODIFIERS: [&str; 7] = [
        "public",
        "final",
        "abstract",
        "static",
        "sealed",
        "non-sealed",
        "strictfp",
    ];
    source.lines().find_map(|line| {
        let t = line.trim();
        if t.starts_with("//") || t.starts_with('*') || t.starts_with("/*") {
            return None;
        }
        let mut words = t
            .split_whitespace()
            .skip_while(|w| MODIFIERS.contains(w) || w.starts_with('@'));
        if words.next() != Some("class") {
            return None;
        }
        let name: String = words
            .next()?
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == '$')
            .collect();
        (!name.is_empty()).then_some(name)
    })
}

#[cfg(test)]
mod tests {
    use super::java_class_name;

    #[test]
    fn finds_public_and_package_private_classes() {
        assert_eq!(
            java_class_name("import java.util.Map;\n\npublic final class Greet {\n}"),
            Some("Greet".into())
        );
        assert_eq!(
            java_class_name("// class Nope\nclass Handler{"),
            Some("Handler".into())
        );
        assert_eq!(java_class_name("interface X {}"), None);
    }
}
