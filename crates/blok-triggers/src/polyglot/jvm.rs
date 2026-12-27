//! JVM polyglot workers. Java and Kotlin handlers are compiled into per-handler packages; one Java
//! bootstrap loads each handler's static `execute(input, ctx)` by reflection from `registry.tsv`.
//! The JVM reads classes while it runs, so each build gets its own content-addressed directory and
//! a failed rebuild never touches the one the running workers use.

use std::fmt::Write as _;
use std::path::Path;

use blok_domain::BlokError;

use super::build::{self, Job, Step, Tree, path_str, read_handler};
use super::deps::Plan;
use super::deps::jvm::{self as jvm_deps, JARS_LOCK, Jar};
use super::{PolyHandler, PolyLang, parts, set_package, tool, types};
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
    let jars = locked_jars(lang, build_dir, handlers, &mut tree).await?;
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
        let package = java_handler(build_dir, &mut tree, &mut javac_args, i, handler)?;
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
    jvm_launch(&job, &[job.path("classes")?], &jars)
}

/// Adds handler `i` to the tree with its generated types and entry (`h<i>.BlokEntry`, which runs
/// its `execute`, typed or on maps); answers its package.
fn java_handler(
    build_dir: &Path,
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
    let clause = format!("package {package};");
    let beside = parts::of(build_dir, handler)?;
    for part in &beside {
        // A public class is in a file of its name, which the user's file already has.
        let name = part.path.file_name().unwrap_or_default().to_string_lossy();
        let rel = format!("src/{package}/{name}");
        tree.handler_copy(rel.clone(), set_package(&part.source, &clause), &part.path);
        javac_args.push(rel);
    }
    let typed = types::for_build(handler, &parts::joined(&source, &beside));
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
    tree.handler_copy(rel.clone(), set_package(&source, &clause), &handler.path);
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
    let jars = locked_jars(lang, build_dir, handlers, &mut tree).await?;
    for (i, handler) in handlers.iter().enumerate() {
        let source = read_handler(handler)?;
        let beside = parts::of(build_dir, handler)?;
        let clause = format!("package h{i}");
        let rel = |stem: &str| format!("src/h{i}/own_{stem}.kt");
        parts::copy_into(&mut tree, &beside, rel, |src| set_package(src, &clause));
        if let Some(types) = types::for_build(handler, &parts::joined(&source, &beside)) {
            for (name, text) in types::type_files(lang, types, Some(&format!("h{i}"))) {
                tree.file(format!("src/h{i}/{name}"), text);
            }
        }
        let source = set_package(&source, &clause);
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
    let steps = kotlin_steps(&jars);
    job.ensure(&tree, handlers, &steps).await?;
    build::prune_generations(build_dir, &gen_dir);
    let own = [job.path("classes")?, job.path("handlers.jar")?];
    jvm_launch(&job, &own, &jars)
}

/// The `blok` sources are read for the handlers' references; javac compiles them.
fn kotlin_steps(jars: &[Jar]) -> [Step; 2] {
    let mut kotlinc_args = compile_classpath(jars);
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
    [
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
    ]
}

/// The jars of the project's `locks/jvm/jars.lock` (ADR 0042), empty when the handlers declare no
/// packages. The lock enters the tree, so a relock gives a new generation; `Job::ensure` installs
/// the jars into its `deps/` (`deps::Plan::apply`).
async fn locked_jars(
    lang: PolyLang,
    build_dir: &Path,
    handlers: &[&PolyHandler],
    tree: &mut Tree,
) -> Result<Vec<Jar>, BlokError> {
    let Some(plan) = Plan::for_build(lang, build_dir, handlers).await? else {
        return Ok(Vec::new());
    };
    let path = plan.locks().join(JARS_LOCK);
    let text = std::fs::read_to_string(&path).map_err(|e| {
        build::error(
            lang,
            "deps_not_locked",
            format!("read {}: {e}", path.display()),
        )
    })?;
    let jars = jvm_deps::parse_lock(&text)
        .map_err(|e| build::error(lang, "node_build_failed", format!("locks/jvm/{e}")))?;
    tree.file(JARS_LOCK, text);
    Ok(jars)
}

/// What `java`, `javac` and `kotlinc` split a class path on.
const CLASSPATH_SEPARATOR: &str = if cfg!(windows) { ";" } else { ":" };

/// `-cp deps/a.jar:deps/b.jar` for javac and kotlinc, nothing without locked jars.
fn compile_classpath(jars: &[Jar]) -> Vec<String> {
    if jars.is_empty() {
        return Vec::new();
    }
    vec![
        "-cp".to_owned(),
        jvm_deps::classpath(jars).join(CLASSPATH_SEPARATOR),
    ]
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
    let classpath = entries.join(CLASSPATH_SEPARATOR);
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
