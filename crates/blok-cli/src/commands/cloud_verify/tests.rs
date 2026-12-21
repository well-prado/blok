//! Each rule of `cloud verify` fails on its own broken folder first.

use super::*;
use crate::commands::managed::test_dir;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

static N: AtomicUsize = AtomicUsize::new(0);

fn tmp() -> PathBuf {
    test_dir(&format!("verify-{}", N.fetch_add(1, Ordering::Relaxed)))
}
use serde_json::json;

const WF: &str = r#"{ "name": "Hello", "trigger": { "http": { "method": "GET", "path": "/" } }, "steps": [{ "name": "now", "node": "time/now@1" }] }"#;
const GENERATED: &str = "# syntax=docker/dockerfile:1\nARG BLOKCTL_IMAGE=ghcr.io/well-prado/blokctl:3.0.0-beta.9\nFROM ${BLOKCTL_IMAGE} AS blok-bin\n\nFROM debian:trixie-slim\nCOPY --from=blok-bin /usr/local/bin/blokctl /usr/local/bin/blokctl\nENTRYPOINT [\"blokctl\", \"serve\", \"--host\", \"0.0.0.0\", \\\n  \"--workers\"]\n";

fn app(blok_json: &Value) -> PathBuf {
    let dir = tmp();
    write(&dir, "blok.json", &blok_json.to_string());
    write(&dir, "workflows/v1/hello/hello.json", WF);
    dir
}

fn write(dir: &Path, rel: &str, text: &str) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn good() -> Value {
    json!({ "name": "shop", "version": "0.1.0", "blok": "3.0.0-beta.10", "runtimes": { "enabled": { "runtime.bun": {} } } })
}

#[tokio::test]
async fn a_blokctl_init_app_is_a_blok_app() {
    let dir = app(&good());
    let v = verify_app(&dir);
    assert_eq!(
        v,
        Verdict {
            ok: true,
            spec: 1,
            name: Some("shop".into()),
            blok: Some("3.0.0-beta.10".into()),
            workflows: 1,
            dockerfile: "generated",
            problems: vec![]
        }
    );
    assert!(
        cmd_cloud_verify(&dir, false)
            .await
            .unwrap()
            .contains("BLOK Cloud can deploy it")
    );
}

#[test]
fn a_workflow_test_file_is_not_a_workflow() {
    let dir = app(&good());
    write(
        &dir,
        "workflows/v1/hello/hello.test.json",
        r#"{ "cases": [] }"#,
    );
    let v = verify_app(&dir);
    assert!(v.ok && v.workflows == 1, "{v:?}");
}

#[tokio::test]
async fn no_blok_json_or_no_blok_3_release_is_refused() {
    let empty = tmp();
    assert!(verify_app(&empty).problems[0].contains("blok.json is missing"));
    let mut cfg = good();
    cfg.as_object_mut().unwrap().remove("blok");
    let none = verify_app(&app(&cfg));
    assert!(!none.ok && none.problems[0].contains("add \"blok\""));
    for bad in [
        json!("2.5.5"),
        json!("3"),
        json!("latest"),
        json!(3),
        json!("3.0.0-"),
    ] {
        let mut cfg = good();
        cfg["blok"] = bad;
        let v = verify_app(&app(&cfg));
        assert!(
            !v.ok && v.problems[0].contains("not a BLOK 3 release"),
            "{v:?}"
        );
    }
    let err = cmd_cloud_verify(&empty, false).await.unwrap_err();
    assert!(
        err.to_string()
            .contains("BLOK Cloud deploys only BLOK apps")
    );
}

#[test]
fn a_name_and_a_blok_runtime_are_required() {
    let mut cfg = good();
    cfg["name"] = json!(" ");
    assert_eq!(
        verify_app(&app(&cfg)).problems,
        vec!["blok.json has no \"name\"".to_owned()]
    );
    cfg = good();
    cfg["runtimes"] = json!({});
    assert!(verify_app(&app(&cfg)).problems[0].contains("enables no runtime"));
    cfg["runtimes"] = json!({ "enabled": ["node"] });
    assert!(verify_app(&app(&cfg)).problems[0].contains("not a BLOK runtime"));
    cfg["runtimes"] = json!({ "enabled": ["runtime.bun"] });
    assert!(verify_app(&app(&cfg)).ok);
}

#[test]
fn an_app_needs_a_workflow_and_every_json_there_is_one() {
    let dir = app(&good());
    std::fs::remove_dir_all(dir.join("workflows")).unwrap();
    assert_eq!(
        verify_app(&dir).problems,
        vec!["no workflow under workflows/: a BLOK app serves at least one".to_owned()]
    );
    write(
        &dir,
        "workflows/v1/c/c.ts",
        "export default workflow({}, async () => {});",
    );
    write(&dir, "workflows/v1/c/types.ts", "export type X = 1;");
    write(&dir, "workflows/v1/r/r.rs", "#[workflow]\nasync fn r() {}");
    assert_eq!(verify_app(&dir).workflows, 2);
    write(
        &dir,
        "workflows/v1/sub/sub.json",
        r#"{ "name": "Sub", "steps": [] }"#,
    );
    assert_eq!(verify_app(&dir).workflows, 3);
    write(
        &dir,
        "workflows/v1/x/x.json",
        r#"{ "name": "x", "trigger": "http" }"#,
    );
    let v = verify_app(&dir);
    assert!(
        !v.ok && v.problems[0].starts_with("workflows/v1/x/x.json is not a BLOK workflow"),
        "{v:?}"
    );
}

#[test]
fn a_project_of_services_is_one_when_every_service_is() {
    let root = json!({ "name": "shop", "blok": "3.0.0-beta.10", "runtimes": { "enabled": ["runtime.bun"] },
        "services": { "api": { "path": "services/api" }, "pay": { "path": "./services/pay/" } } });
    let dir = tmp();
    write(&dir, "blok.json", &root.to_string());
    for s in ["api", "pay"] {
        write(
            &dir,
            &format!("services/{s}/blok.json"),
            &good().to_string(),
        );
        write(&dir, &format!("services/{s}/workflows/v1/a/a.json"), WF);
    }
    assert!(verify_app(&dir).ok);
    write(
        &dir,
        "services/pay/blok.json",
        r#"{ "name": "pay", "runtimes": { "enabled": ["runtime.bun"] } }"#,
    );
    let v = verify_app(&dir);
    assert!(!v.ok && v.problems[0].starts_with("service pay: "), "{v:?}");
}

fn dockerfile(text: &str) -> Verdict {
    let mut v = Verdict {
        ok: false,
        spec: 1,
        name: None,
        blok: None,
        workflows: 0,
        dockerfile: "generated",
        problems: vec![],
    };
    check_dockerfile(text, &mut v);
    v
}

#[test]
fn the_generated_dockerfile_is_a_blok_image_and_others_are_not() {
    assert_eq!(
        (
            dockerfile(GENERATED).dockerfile,
            dockerfile(GENERATED).problems.len()
        ),
        ("blok", 0)
    );
    assert_eq!(
        dockerfile("FROM node:22\nCMD [\"node\", \"server.js\"]\n")
            .problems
            .len(),
        2
    );
    let other = dockerfile(&GENERATED.replace("[\"blokctl\", \"serve\"", "[\"node\", \"serve\""));
    assert_eq!(other.dockerfile, "foreign");
    assert!(other.problems[0].contains("blokctl serve"));
    assert_eq!(
        dockerfile(&format!("{GENERATED}ENTRYPOINT [\"sh\", \"-c\", \"x\"]\n")).dockerfile,
        "foreign"
    );
    assert_eq!(
        dockerfile(&GENERATED.replace(
            "ENTRYPOINT [\"blokctl\", \"serve\", \"--host\", \"0.0.0.0\", \\\n  \"--workers\"]",
            "ENTRYPOINT blokctl serve"
        ))
        .dockerfile,
        "foreign"
    );
    assert!(
        dockerfile(&GENERATED.replace("FROM ${BLOKCTL_IMAGE}", "FROM ghcr.io/x/blokctl:1"))
            .problems[0]
            .contains("BLOK base image")
    );
    // A multibyte character where ENTRYPOINT's space would be does not panic.
    assert_eq!(dockerfile("ENTRYPOINTé\n").dockerfile, "foreign");
}

#[test]
fn the_app_s_own_dockerfile_is_read_from_the_folder() {
    let dir = app(&good());
    write(&dir, "Dockerfile", "FROM node:22\n");
    let v = verify_app(&dir);
    assert_eq!((v.ok, v.dockerfile), (false, "foreign"));
    write(&dir, "Dockerfile", GENERATED);
    assert_eq!(verify_app(&dir).dockerfile, "blok");
}

/// BLOK-193: a folder shaped like a BLOK app that fails `blokctl check` is refused too.
#[tokio::test]
async fn an_app_that_fails_check_is_refused() {
    let dir = app(&good());
    write(
        &dir,
        "workflows/v1/broken/broken.json",
        r#"{ "name": "Broken", "trigger": { "http": { "method": "GET", "path": "/b" } }, "steps": [{ "name": "x", "node": "no/such-node@1" }] }"#,
    );
    assert!(verify_app(&dir).ok, "the shape alone passes");
    let v = verify_and_check(&dir).await;
    assert!(!v.ok);
    assert!(v.problems[0].starts_with("blokctl check fails"), "{v:?}");
    let err = cmd_cloud_verify(&dir, false).await.unwrap_err();
    assert!(err.to_string().contains("no/such-node@1"), "{err}");
}
