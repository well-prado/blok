//! Argument parsing, request bodies and the hand-over, against a local mock of the control plane.

use serde_json::json;

use super::*;
use crate::commands::cloud_hosts::tests::{mock, scratch};

const KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n";

fn secrets() -> Result<Secrets, BlokError> {
    let dir = scratch("bootstrap-folder").map_err(|e| cli_io("scratch", &e))?;
    let text = r#"{"connections":{
        "root-key":{"provider":"root-key","fields":{"key":"a2V5"}},
        "jwt":{"provider":"jwt","fields":{"secret":"sessions"}}}}"#;
    std::fs::create_dir_all(dir.join(".blok")).map_err(|e| cli_io("mkdir", &e))?;
    std::fs::write(dir.join(".blok/connections.secret.json"), text)
        .map_err(|e| cli_io("write", &e))?;
    Secrets::load_or_make(&dir)
}

fn opts(key: PathBuf) -> Bootstrap {
    Bootstrap {
        db: "postgres://cp:secret@db.example/cloud".into(),
        host: "admin@203.0.113.10".into(),
        ssh_port: 22,
        ssh_key: key,
        control_plane: PathBuf::from("control-plane"),
        image: "ghcr.io/well-prado/blok-cloud:3.0.0".into(),
        operator: Operator::Token("bkc_op".into()),
        app: DEFAULT_APP.into(),
    }
}

#[test]
fn parses_the_target() -> Result<(), BlokError> {
    assert_eq!(
        parse_target("admin@203.0.113.10")?,
        ("admin".into(), "203.0.113.10".into())
    );
    assert_eq!(
        parse_target("203.0.113.10")?,
        ("root".into(), "203.0.113.10".into())
    );
    assert!(parse_target("@1.2.3.4").is_err());
    assert!(parse_target("root@").is_err());
    assert!(parse_target("root@a b").is_err());
    Ok(())
}

#[test]
fn takes_only_postgres_and_a_token() {
    assert!(database(Some("postgres://u@h/d".into())).is_ok());
    assert!(database(Some("postgresql://u@h/d".into())).is_ok());
    assert!(database(Some("sqlite://x".into())).is_err());
    assert!(matches!(
        operator(Some(" bkc_1 ".into()), Some("me@example.com".into())),
        Ok(Operator::Token(t)) if t == "bkc_1"
    ));
}

#[test]
fn never_prints_the_database_or_the_token() {
    let text = format!("{:?}", opts(PathBuf::from("k")));
    assert!(!text.contains("secret"));
    assert!(!text.contains("bkc_op"));
}

#[test]
fn the_first_host_has_every_role_and_the_app_one_instance() -> Result<(), BlokError> {
    let host = first_host(&opts(PathBuf::from("k")))?;
    assert_eq!(
        (host.ssh_user.as_str(), host.address.as_str()),
        ("admin", "203.0.113.10")
    );
    assert_eq!(host.name, "203-0-113-10");
    assert!(host.roles.is_empty(), "none means every role");
    assert_eq!(
        self_app_body("blok-cloud", "postgres://x", &secrets()?, |name| {
            (name == "BLOK_PUBLIC_URL").then(|| "https://cloud.example.com".to_owned())
        }),
        json!({ "name": "blok-cloud", "instances_min": 1, "instances_max": 1, "env": {
            "DATABASE_URL": "postgres://x",
            "BLOK_JWT_SECRET": "sessions",
            "BLOK_CONNECTIONS_JSON": r#"{"jwt":{"secret":"sessions"},"root-key":{"key":"a2V5"}}"#,
            "BLOK_PUBLIC_URL": "https://cloud.example.com",
        } })
    );
    Ok(())
}

#[test]
fn reads_host_and_app_states() -> Result<(), BlokError> {
    assert_eq!(
        host_ready(&json!({ "id": "h", "state": "bootstrapping" }))?,
        None
    );
    assert_eq!(
        host_ready(&json!({ "host": { "id": "h", "state": "ready" } }))?,
        Some("h".into())
    );
    assert!(host_ready(&json!({ "state": "failed", "error": "host key changed" })).is_err());
    assert_eq!(
        app_healthy(
            &json!({ "blueprint": { "instances": [{ "state": "running", "health": "starting" }] } })
        )?,
        None
    );
    assert_eq!(
        app_healthy(
            &json!({ "blueprint": { "instances": [{ "state": "running", "health": "healthy" }] } })
        )?,
        Some(())
    );
    Ok(())
}

#[test]
fn serve_runs_with_workers_on_the_port_and_the_database() -> Result<(), Box<dyn std::error::Error>>
{
    let dir = scratch("bootstrap-serve")?;
    let cmd = serve_command(
        Path::new("/bin/blokctl"),
        &dir,
        4123,
        "postgres://x",
        &secrets()?,
        &dir.join("log"),
    )?;
    let std = cmd.as_std();
    let args: Vec<_> = std
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert_eq!(args, ["serve", "--workers", "--port", "4123"]);
    assert_eq!(std.get_current_dir(), Some(dir.as_path()));
    let db = std
        .get_envs()
        .find(|(k, _)| *k == "DATABASE_URL")
        .and_then(|(_, v)| v);
    assert_eq!(
        db.map(|v| v.to_string_lossy().into_owned()).as_deref(),
        Some("postgres://x")
    );
    assert!(free_port()? > 0);
    Ok(())
}

#[tokio::test]
async fn hands_the_control_plane_over_to_its_host() -> Result<(), Box<dyn std::error::Error>> {
    let (url, mock) = mock().await?;
    wait_ready(&url, Duration::from_secs(5)).await?;
    let dir = scratch("bootstrap-hand-over")?;
    let key = dir.join("id");
    std::fs::write(&key, KEY)?;
    let mut api = Api::with_token(&url, "bkc_op").await?;
    let fast = (Duration::from_secs(5), Duration::from_millis(10));
    hand_over(&mut api, &opts(key), &secrets()?, [fast, fast]).await?;
    let seen = mock.requests();
    let routes: Vec<String> = seen.iter().map(|(m, p, _, _)| format!("{m} {p}")).collect();
    assert_eq!(
        routes,
        [
            "GET /ready",
            "POST /v1/tokens/exchange",
            "POST /v1/hosts",
            "GET /v1/hosts/hst_1",
            "GET /v1/hosts/hst_1",
            "POST /v1/host-apps",
            "POST /v1/host-apps/blok-cloud/deploys",
            "GET /v1/host-apps/blok-cloud",
            "GET /v1/host-apps/blok-cloud",
        ]
    );
    assert_eq!(seen[2].2["ssh_user"], "admin");
    assert_eq!(seen[2].2["ssh_key"], KEY);
    assert_eq!(seen[5].2["team_id"], "team_me");
    assert_eq!(
        seen[5].2["env"]["DATABASE_URL"],
        "postgres://cp:secret@db.example/cloud"
    );
    assert_eq!(
        seen[6].2,
        json!({ "image": "ghcr.io/well-prado/blok-cloud:3.0.0" })
    );
    Ok(())
}

#[tokio::test]
async fn a_new_install_makes_its_owner_and_a_token() -> Result<(), Box<dyn std::error::Error>> {
    let (url, mock) = mock().await?;
    assert!(Api::is_first_run(&url).await?);
    let owner = |password: Option<&str>| Operator::Owner {
        email: "me@example.com".into(),
        password: password.map(ToOwned::to_owned),
    };
    assert_eq!(sign_in(&url, &owner(None), true).await?, "bkc_made");
    let seen = mock.requests();
    assert_eq!(seen[1].1, "/auth/signup");
    assert_eq!(seen[1].2["email"], "me@example.com");
    assert!(seen[1].2["password"].as_str().unwrap_or_default().len() >= 40);
    assert_eq!(
        (seen[2].1.as_str(), seen[2].3.as_str()),
        ("/v1/tokens", "Bearer acc_owner")
    );
    assert_eq!(seen[2].2["expires_in_days"], 1);
    // A database in use: the owner signs in with the password, and without one nothing is sent.
    assert!(sign_in(&url, &owner(None), false).await.is_err());
    assert_eq!(mock.requests().len(), 3);
    assert_eq!(sign_in(&url, &owner(Some("pw")), false).await?, "bkc_made");
    assert_eq!(mock.requests()[3].1, "/auth/login");
    Ok(())
}

#[tokio::test]
async fn a_host_that_never_gets_ready_times_out() -> Result<(), Box<dyn std::error::Error>> {
    let (url, _mock) = mock().await?;
    let mut api = Api::with_token(&url, "bkc_op").await?;
    let never = |_: &Value| Ok::<Option<()>, BlokError>(None);
    let quick = (Duration::from_millis(30), Duration::from_millis(10));
    assert!(
        poll(
            &mut api,
            "/v1/hosts/hst_9",
            "install the host",
            quick,
            never
        )
        .await
        .is_err()
    );
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn terminate_stops_the_child_with_sigterm() -> Result<(), Box<dyn std::error::Error>> {
    let mut cmd = tokio::process::Command::new("sleep");
    cmd.arg("60").process_group(0).kill_on_drop(true);
    let child = cmd.spawn()?;
    let start = Instant::now();
    terminate(child, Duration::from_secs(10)).await;
    assert!(start.elapsed() < Duration::from_secs(5));
    Ok(())
}
