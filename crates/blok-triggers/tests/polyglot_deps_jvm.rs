//! ADR 0042, Java and Kotlin: a Java and a Kotlin handler import `org.apache.commons:commons-lang3`
//! from their contracts' `uses.packages`; Maven locks it once into `locks/jvm/jars.lock`, the
//! workers build and run with the locked jars, and a jar whose SHA-256 differs from the lock is
//! refused. Needs `BLOK_POLYGLOT_E2E=1`, a JDK, `kotlinc`, Maven, curl and Maven Central.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::sync::Arc;

use blok_domain::{JsonSchema, NodeContract};
use blok_engine::EngineBuilder;
use blok_triggers::deps::{self, jvm::JARS_LOCK};
use blok_triggers::{
    PolyHandler, PolyLang, PolyglotNodeHandler, PolyglotWorkers, discover_poly_handler,
    polyglot_required,
};
use serde_json::json;

const LANG3: &str = "org.apache.commons:commons-lang3";
const VERSION: &str = "3.17.0";

const JAVA: &str = r#"import java.util.Map;
import org.apache.commons.lang3.StringUtils;

public final class Caps {
    public static Object execute(Map<String, Object> input, Map<String, Object> ctx) {
        return Map.of("text", StringUtils.capitalize((String) input.get("text")) + " from java");
    }
}
"#;

const KOTLIN: &str = r#"import org.apache.commons.lang3.StringUtils

fun execute(input: Map<String, Any?>, ctx: Map<String, Any?>): Any? =
    mapOf("text" to StringUtils.capitalize(input["text"] as String) + " from kotlin")
"#;

fn tool_ok(name: &str, arg: &str) -> bool {
    let key = format!("BLOK_{}_BIN", name.to_ascii_uppercase());
    let bin = std::env::var(key).unwrap_or_else(|_| name.to_owned());
    std::process::Command::new(bin)
        .arg(arg)
        .output()
        .is_ok_and(|out| out.status.success())
}

/// Whether to run; skipping fails when `BLOK_POLYGLOT_REQUIRE` names java or kotlin.
fn ready() -> bool {
    let why = if std::env::var("BLOK_POLYGLOT_E2E").as_deref() != Ok("1") {
        "compiled workers are off (set BLOK_POLYGLOT_E2E=1)"
    } else if !["javac", "kotlinc", "mvn", "curl"].iter().all(|t| {
        tool_ok(
            t,
            if *t == "kotlinc" {
                "-version"
            } else {
                "--version"
            },
        )
    }) {
        "javac, kotlinc, mvn or curl is not installed"
    } else {
        return true;
    };
    for lang in ["java", "kotlin"] {
        assert!(!polyglot_required(lang), "{lang} is required but {why}");
    }
    eprintln!("skip java/kotlin packages: {why}");
    false
}

fn project(tag: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-deps-jvm-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn handler(dir: &std::path::Path, name: &str, file: &str, source: &str) -> PolyHandler {
    let node_dir = dir.join("nodes/v1").join(name);
    std::fs::create_dir_all(&node_dir).unwrap();
    let contract = node_dir.join(format!("{name}.contract.json"));
    std::fs::write(&contract, "{}").unwrap();
    std::fs::write(node_dir.join(file), source).unwrap();
    let (lang, path) = discover_poly_handler(&contract).unwrap();
    PolyHandler {
        lang,
        node_id: format!("demo/{name}@1"),
        path,
        types: None,
    }
}

fn uses(pairs: &[(&str, &str)]) -> BTreeMap<String, BTreeMap<String, String>> {
    pairs
        .iter()
        .map(|(node, version)| {
            let packages = BTreeMap::from([(LANG3.to_owned(), (*version).to_owned())]);
            ((*node).to_owned(), packages)
        })
        .collect()
}

fn contract(id: &str) -> NodeContract {
    let props = BTreeMap::from([("text".to_owned(), JsonSchema::kind("string"))]);
    NodeContract::new(
        id,
        JsonSchema::object(props.clone(), vec!["text".to_owned()]),
        JsonSchema::object(props, vec!["text".to_owned()]).closed(),
    )
}

#[test]
fn java_and_kotlin_share_one_lock_and_conflicts_name_both_nodes() {
    let dir = project("wanted");
    let handlers = [
        handler(&dir, "caps", "caps.java", JAVA),
        handler(&dir, "kcaps", "kcaps.kt", KOTLIN),
    ];
    let wanted = deps::wanted(
        &handlers,
        &uses(&[("demo/caps@1", VERSION), ("demo/kcaps@1", VERSION)]),
    )
    .unwrap();
    assert_eq!(wanted.keys().copied().collect::<Vec<_>>(), [PolyLang::Java]);
    assert_eq!(wanted[&PolyLang::Java].len(), 1);
    assert_eq!(
        deps::locks_dir(&dir, PolyLang::Kotlin),
        dir.join("locks/jvm")
    );

    let err = deps::wanted(
        &handlers,
        &uses(&[("demo/caps@1", VERSION), ("demo/kcaps@1", "3.16.0")]),
    )
    .unwrap_err();
    assert!(
        err.contains("demo/caps@1") && err.contains("demo/kcaps@1"),
        "{err}"
    );
    let err = deps::wanted(&handlers, &uses(&[("demo/caps@1", "[3.0,4.0)")])).unwrap_err();
    assert!(err.contains("exact"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `deps lock` for the JVM: the generated pom.xml resolved by Maven, `jars.lock` copied to
/// `locks/jvm/`.
fn lock(dir: &std::path::Path, handlers: &[PolyHandler]) -> String {
    // Two Maven runs filling one empty local repository at once can trip over each other.
    static MAVEN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one = MAVEN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let wanted = deps::wanted(
        handlers,
        &uses(&[("demo/caps@1", VERSION), ("demo/kcaps@1", VERSION)]),
    )
    .unwrap();
    let backend = deps::backend(PolyLang::Kotlin).unwrap();
    let scratch = dir.join(".blok/deps/jvm");
    backend
        .write_manifest(&scratch, &wanted[&PolyLang::Java])
        .unwrap();
    let written = backend.resolve(&scratch).unwrap();
    let locks = deps::locks_dir(dir, PolyLang::Java);
    std::fs::create_dir_all(&locks).unwrap();
    for file in written {
        std::fs::copy(&file, locks.join(file.file_name().unwrap())).unwrap();
    }
    std::fs::read_to_string(locks.join(JARS_LOCK)).unwrap()
}

#[tokio::test]
async fn java_and_kotlin_handlers_run_with_locked_jars() {
    if !ready() {
        return;
    }
    let dir = project("run");
    let handlers = vec![
        handler(&dir, "caps", "caps.java", JAVA),
        handler(&dir, "kcaps", "kcaps.kt", KOTLIN),
    ];
    let text = lock(&dir, &handlers);
    assert!(
        text.contains(&format!("requested {LANG3}:{VERSION}\n")),
        "{text}"
    );
    assert!(text.contains(&format!("\n{LANG3}:{VERSION} ")), "{text}");

    let workers = Arc::new(PolyglotWorkers::new(&dir, handlers.clone()));
    let mut builder = EngineBuilder::new();
    for h in &handlers {
        let node = PolyglotNodeHandler::new(contract(&h.node_id), h.clone(), Arc::clone(&workers));
        builder = builder.node(Arc::new(node));
    }
    let (engine, _) = builder.build().unwrap();
    for (id, from) in [("demo/caps@1", "java"), ("demo/kcaps@1", "kotlin")] {
        let out = engine.call(id, json!({ "text": "ada" })).await.unwrap();
        assert_eq!(out["text"], format!("Ada from {from}"));
    }
    for lang in [PolyLang::Java, PolyLang::Kotlin] {
        let build = blok_triggers::poly_build_dir(&dir, lang);
        let generation = std::fs::read_dir(&build)
            .unwrap()
            .flatten()
            .find(|e| e.file_name().to_string_lossy().starts_with("gen-"))
            .unwrap()
            .path();
        let jar = generation.join("deps/org.apache.commons_commons-lang3-3.17.0.jar");
        assert!(jar.is_file(), "{} jar beside the classes", lang.slug());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_jar_whose_hash_differs_from_the_lock_is_refused() {
    if !ready() {
        return;
    }
    let dir = project("tamper");
    let handlers = [handler(&dir, "caps", "caps.java", JAVA)];
    let text = lock(&dir, &handlers);
    let backend = deps::backend(PolyLang::Java).unwrap();
    let good = dir.join("good");
    std::fs::create_dir_all(&good).unwrap();
    std::fs::write(good.join(JARS_LOCK), &text).unwrap();
    backend.install_frozen(&good).unwrap();
    assert!(
        good.join("deps/org.apache.commons_commons-lang3-3.17.0.jar")
            .is_file()
    );

    let line = text
        .lines()
        .find(|l| l.starts_with(&format!("{LANG3}:")))
        .unwrap();
    let (coords, sha) = line.split_once(' ').unwrap();
    let flipped: String = sha
        .chars()
        .enumerate()
        .map(|(i, c)| {
            if i == 0 {
                if c == '0' { '1' } else { '0' }
            } else {
                c
            }
        })
        .collect();
    let bad = dir.join("bad");
    std::fs::create_dir_all(&bad).unwrap();
    std::fs::write(
        bad.join(JARS_LOCK),
        text.replace(line, &format!("{coords} {flipped}")),
    )
    .unwrap();
    let err = backend.install_frozen(&bad).unwrap_err();
    assert!(err.contains("SHA-256") && err.contains(&flipped), "{err}");
    assert!(
        !bad.join("deps/org.apache.commons_commons-lang3-3.17.0.jar")
            .exists()
    );
    let _ = std::fs::remove_dir_all(&dir);
}
