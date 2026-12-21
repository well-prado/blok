//! JVM polyglot workers. Java and Kotlin handlers are compiled into per-handler packages; one Java
//! bootstrap loads each handler's static `execute(input, ctx)` by reflection from `registry.tsv`.
//! The JVM reads classes while it runs, so each build gets its own content-addressed directory and
//! a failed rebuild never touches the one the running workers use.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;

use super::build::{self, Job, Step, Tree, path_str, read_handler};
use super::{PolyHandler, PolyLang, set_package, tool, types};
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
    let mut javac_args: Vec<String> = [
        "-encoding",
        "UTF-8",
        "--release",
        JAVA_RELEASE,
        "-d",
        "classes",
    ]
    .map(String::from)
    .to_vec();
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
    let steps = [Step::new(tool("javac"), javac_args)];
    job.ensure(&tree, handlers, &steps).await?;
    build::prune_generations(build_dir, &gen_dir);
    jvm_launch(&job, &job.path("classes")?)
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
    let steps = [
        Step::new(
            tool("kotlinc"),
            // The `blok` sources are read for the handlers' references; javac compiles them.
            [
                "src",
                "lib",
                "-include-runtime",
                "-nowarn",
                "-d",
                "handlers.jar",
            ],
        ),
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
    let classpath = format!("{}:{}", job.path("classes")?, job.path("handlers.jar")?);
    jvm_launch(&job, &classpath)
}

/// The bootstrap, the `blok` package and the registry, the same for Java and Kotlin.
fn jvm_files(tree: &mut Tree, registry: String) {
    tree.file("BlokWorker.java", JVM_WORKER);
    for (path, source) in JVM_BLOK {
        tree.file(path, source);
    }
    tree.file("registry.tsv", registry);
}

fn jvm_launch(job: &Job<'_>, classpath: &str) -> Result<WorkerLaunch, BlokError> {
    Ok(WorkerLaunch::new(
        job.lang.runtime_id(),
        tool("java"),
        [
            "-XX:+UseSerialGC".to_owned(),
            "-cp".to_owned(),
            classpath.to_owned(),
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
