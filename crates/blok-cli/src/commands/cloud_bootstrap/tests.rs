//! Argument parsing, request bodies and the hand-over, against a local mock of the control plane.

use serde_json::json;

use super::*;
use crate::commands::cloud_hosts::tests::{mock, scratch};

const KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n";

fn opts(key: PathBuf) -> Bootstrap {
    Bootstrap {
        db: "postgres://cp:secret@db.example/cloud".into(),
        host: "admin@203.0.113.10".into(),
        ssh_port: 22,
        ssh_key: key,
        control_plane: PathBuf::from("control-plane"),
        image: "ghcr.io/well-prado/blok-cloud:3.0.0".into(),
        token: "bkc_op".into(),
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
    assert_eq!(token(Some(" bkc_1 ".into())).ok().as_deref(), Some("bkc_1"));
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
        self_app_body("blok-cloud", "postgres://x"),
        json!({ "name": "blok-cloud", "instances_min": 1, "instances_max": 1,
                "env": { "DATABASE_URL": "postgres://x" } })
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
        app_healthy(&json!({ "instances": [{ "state": "starting" }] }))?,
        None
    );
    assert_eq!(
        app_healthy(&json!({ "url": "https://c.example", "instances": [{ "state": "healthy" }] }))?,
        Some("https://c.example".into())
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
    let out = hand_over(&mut api, &opts(key), [fast, fast]).await?;
    assert_eq!(out, "https://cloud.example.com");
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
