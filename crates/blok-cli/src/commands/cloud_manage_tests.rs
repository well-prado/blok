use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{Method, Uri};

use super::*;

type Seen = Arc<Mutex<Vec<(String, Value)>>>;

/// The panel's answer to `METHOD /path` (query left out).
fn answer(method: &Method, path: &str) -> Value {
    let projects = json!({ "projects": [
        { "id": "prj_1", "name": "forge", "slug": "forge", "status": "running", "plan": "always_on",
          "url": "https://forge.example.com", "last_deploy": { "n": 42 } },
        { "id": "prj_2", "name": "plane", "slug": "plane", "status": "asleep", "plan": "hibernate" }
    ]});
    match (method.as_str(), path) {
        ("GET", "/v1/projects") => projects,
        ("POST", "/v1/projects/prj_1/rollback") => json!({ "deploy_id": "dep_43", "n": 43 }),
        ("GET", "/v1/keys/cli") => json!({ "kid": "kid1", "jwk": {
            "kty": "EC", "crv": "P-256",
            "x": "axfR8uEsQkf4vOblY6RA8ncDfYEt6zOg9KE5RdiYwpY",
            "y": "T-NC4v4af5uO5-tKfA-eFivOM1drMV7Oy7ZAaDe_UfU"
        }}),
        ("PATCH", "/v1/projects/prj_1/pending") => json!({ "project_id": "prj_1", "env": [] }),
        ("GET", "/v1/projects/prj_1/environments") => json!({ "environments": [
            { "name": "production", "project_id": "prj_1" }, { "name": "staging", "project_id": "prj_9" }
        ]}),
        ("GET", "/v1/projects/prj_9/settings") => json!({
            "env": [
                { "key": "API_URL", "kind": "variable", "value": "https://old" },
                { "key": "GONE", "kind": "variable", "value": "x" },
                { "key": "TOKEN", "kind": "secret", "set": true }
            ],
            "pending": { "env": [
                { "key": "API_URL", "kind": "variable", "value": "https://new", "team": true },
                { "key": "GONE", "remove": true },
                { "key": "BLOK_PUBLIC_NAME", "kind": "public", "value": "Two words" }
            ] }
        }),
        ("GET", "/v1/projects/prj_1/logs") => json!({ "lines": [
            { "t": "2026-12-22T10:00:00Z", "level": "info", "source": "stdout", "text": "one" },
            { "t": "2026-12-22T10:00:01Z", "level": "info", "source": "stderr", "text": "two" }
        ], "next": "2026-12-22T10:00:01Z" }),
        ("POST", "/v1/projects/prj_1/deploys") => json!({ "deploy_id": "dep_44", "n": 44 }),
        _ => json!({}),
    }
}

/// A panel stand-in on a free port that records `METHOD /path?query` and each JSON body.
async fn panel() -> (Api, Seen) {
    let seen: Seen = Arc::default();
    let app = Router::new()
        .fallback(
            |State(seen): State<Seen>, method: Method, uri: Uri, body: Bytes| async move {
                let parsed = serde_json::from_slice(&body).unwrap_or(Value::Null);
                if let Ok(mut seen) = seen.lock() {
                    seen.push((format!("{method} {uri}"), parsed));
                }
                axum::Json(answer(&method, uri.path()))
            },
        )
        .with_state(Arc::clone(&seen));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await });
    let api = Api::for_tests(&format!("http://{addr}")).unwrap();
    (api, seen)
}

fn calls(seen: &Seen) -> Vec<(String, Value)> {
    seen.lock().map(|s| s.clone()).unwrap_or_default()
}

#[tokio::test]
async fn logs_come_from_the_panel() {
    let (mut api, seen) = panel().await;
    let mut lines = Vec::new();
    super::super::cloud_api::print_logs(&mut api, "forge", false, |l| lines.push(l.to_owned()))
        .await
        .unwrap();
    assert_eq!(lines, ["one", "two"]);
    assert_eq!(calls(&seen)[1].0, "GET /v1/projects/prj_1/logs?after=");
}

#[tokio::test]
async fn ls_prints_a_table_and_json_the_panels_answer() {
    let (mut api, _) = panel().await;
    let out = list_projects(&mut api, false).await.unwrap();
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "NAME   STATUS   PLAN       DEPLOY  URL");
    assert_eq!(
        lines[1],
        "forge  running  always_on  #42     https://forge.example.com"
    );
    assert_eq!(lines[2], "plane  asleep   hibernate  -       -");
    let json: Value = serde_json::from_str(&list_projects(&mut api, true).await.unwrap()).unwrap();
    assert_eq!(json["projects"][0]["name"], "forge");
}

#[tokio::test]
async fn rollback_finds_the_project_and_posts_the_deploy_number() {
    let (mut api, seen) = panel().await;
    let out = rollback(&mut api, "forge", 41, false).await.unwrap();
    assert!(
        out.starts_with("Rolling forge back to deploy #41 (deploy #43 queued)."),
        "{out}"
    );
    let calls = calls(&seen);
    assert_eq!(calls[0].0, "GET /v1/projects");
    assert_eq!(calls[1].0, "POST /v1/projects/prj_1/rollback");
    assert_eq!(calls[1].1, json!({ "deploy_n": 41 }));
    let err = rollback(&mut api, "nope", 1, false).await.unwrap_err();
    assert!(err.to_string().contains("no project named nope"), "{err}");
}

#[tokio::test]
async fn vars_set_stages_plain_values_and_seals_secrets() {
    let (mut api, seen) = panel().await;
    let pairs = vec!["MODE=fast".to_owned()];
    vars(
        &mut api,
        Path::new("."),
        "forge",
        VarsAction::Set {
            pairs,
            secret: false,
            public: false,
            apply: false,
        },
        false,
    )
    .await
    .unwrap();
    let pairs = vec!["API_KEY=s3cr3t=x".to_owned()];
    let set = VarsAction::Set {
        pairs,
        secret: true,
        public: false,
        apply: true,
    };
    let out = vars(&mut api, Path::new("."), "forge", set, false)
        .await
        .unwrap();
    assert!(out.contains("deploy #44 applies them"), "{out}");
    let calls = calls(&seen);
    let patches: Vec<&Value> = calls
        .iter()
        .filter(|c| c.0.starts_with("PATCH"))
        .map(|c| &c.1)
        .collect();
    assert_eq!(
        patches[0],
        &json!({ "env": [{ "key": "MODE", "kind": "variable", "value": "fast" }] })
    );
    let sealed = patches[1]["env"][0]["value"].as_str().unwrap_or_default();
    assert_eq!(patches[1]["env"][0]["kind"], "secret");
    assert!(
        sealed.starts_with("e2.kid1.") && !sealed.contains("s3cr3t"),
        "{sealed}"
    );
    let deploy = calls
        .iter()
        .find(|c| c.0 == "POST /v1/projects/prj_1/deploys")
        .unwrap();
    assert_eq!(deploy.1, json!({ "apply_pending": true }));
}

#[tokio::test]
async fn vars_pull_writes_what_the_next_deploy_has_and_never_a_secret() {
    let (mut api, _) = panel().await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(".env.local"), "TOKEN=mine\nAPI_URL=x\n").unwrap();
    std::fs::write(
        dir.path().join("blok.json"),
        r#"{ "name": "forge", "version": "0.1.0" }"#,
    )
    .unwrap();
    let pull = |environment: Option<&str>| VarsAction::Pull {
        environment: environment.map(str::to_owned),
        file: ".env.local".into(),
    };
    let out = vars(&mut api, dir.path(), "forge", pull(Some("staging")), false)
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.path().join(".env.local")).unwrap(),
        "TOKEN=mine\nAPI_URL=https://new\nBLOK_PUBLIC_NAME=\"Two words\"\n"
    );
    assert!(out.contains("not downloaded: TOKEN"), "{out}");
    assert!(out.contains("lists them: API_URL.\n"), "{out}");
    let missing = vars(&mut api, dir.path(), "forge", pull(Some("qa")), false).await;
    assert!(
        missing
            .unwrap_err()
            .to_string()
            .contains("no qa environment")
    );
}

#[tokio::test]
async fn vars_set_refuses_a_pair_without_equals_and_unset_stages_removals() {
    let (mut api, seen) = panel().await;
    let set = VarsAction::Set {
        pairs: vec!["NOPE".to_owned()],
        secret: false,
        public: false,
        apply: false,
    };
    assert!(
        vars(&mut api, Path::new("."), "forge", set, false)
            .await
            .is_err()
    );
    let unset = VarsAction::Unset {
        keys: vec!["OLD".to_owned()],
        apply: false,
    };
    vars(&mut api, Path::new("."), "forge", unset, false)
        .await
        .unwrap();
    let calls = calls(&seen);
    let patch = calls.iter().find(|c| c.0.starts_with("PATCH")).unwrap();
    assert_eq!(
        patch.1,
        json!({ "env": [{ "key": "OLD", "remove": true }] })
    );
}

#[tokio::test]
async fn env_rm_needs_yes_and_sends_the_confirm_name() {
    let (mut api, seen) = panel().await;
    let rm = |yes| EnvAction::Rm {
        env: "staging".to_owned(),
        yes,
    };
    assert!(env(&mut api, "forge", rm(false), false).await.is_err());
    env(&mut api, "forge", rm(true), false).await.unwrap();
    let calls = calls(&seen);
    let del = calls.iter().find(|c| c.0.starts_with("DELETE")).unwrap();
    assert_eq!(del.0, "DELETE /v1/projects/prj_1/environments/staging");
    assert_eq!(del.1, json!({ "confirm_name": "staging" }));
}

#[test]
fn vars_ls_hides_secrets_and_lists_staged_changes() {
    let settings = json!({
        "env": [{ "key": "MODE", "kind": "variable", "value": "fast" }, { "key": "KEY", "kind": "secret", "set": true }],
        "pending": { "env": [{ "key": "OLD", "remove": true }] }
    });
    let out = describe_vars(&settings);
    assert!(out.contains("MODE  variable  fast\n"), "{out}");
    assert!(out.contains("KEY   secret    (secret)\n"), "{out}");
    assert!(
        out.contains(
            "Staged (applied on the next deploy):\nKEY  KIND  VALUE\nOLD  -     (removed)\n"
        ),
        "{out}"
    );
}

#[test]
fn the_commands_parse_under_blokctl_cloud() {
    use clap::{CommandFactory as _, Parser as _};
    crate::Cli::command().debug_assert();
    let parse = |args: &[&str]| {
        crate::Cli::try_parse_from(args)
            .map(|_| ())
            .map_err(|e| e.to_string())
    };
    assert!(parse(&["blokctl", "cloud", "ls", "--json"]).is_ok());
    assert!(parse(&["blokctl", "cloud", "rollback", "forge", "41"]).is_ok());
    assert!(
        parse(&[
            "blokctl",
            "cloud",
            "promote",
            "forge",
            "--to",
            "production",
            "--n",
            "3"
        ])
        .is_ok()
    );
    assert!(
        parse(&[
            "blokctl", "cloud", "vars", "set", "A=1", "--secret", "--apply", "--name", "forge"
        ])
        .is_ok()
    );
    assert!(
        parse(&[
            "blokctl",
            "cloud",
            "env",
            "add",
            "staging",
            "--plan",
            "always-on"
        ])
        .is_ok()
    );
    assert!(parse(&["blokctl", "cloud", "backups", "restore", "bkp_1", "--json"]).is_ok());
    assert!(
        parse(&[
            "blokctl", "cloud", "vars", "set", "A=1", "--secret", "--public"
        ])
        .is_err()
    );
}
