//! Request bodies and the API calls, against a local mock of the control plane.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, Uri};
use serde_json::{Value, json};

use super::*;

/// One request the mock received: method, path, body, `Authorization`.
pub(crate) type Seen = (String, String, Value, String);

#[derive(Clone, Default)]
pub(crate) struct Mock {
    pub seen: Arc<Mutex<Vec<Seen>>>,
    hits: Arc<Mutex<BTreeMap<String, usize>>>,
}

impl Mock {
    pub(crate) fn requests(&self) -> Vec<Seen> {
        self.seen.lock().map(|s| s.clone()).unwrap_or_default()
    }
}

/// The control plane's answers: a host turns `ready` and an app `healthy` on their second read.
fn answer(method: &Method, path: &str, body: &Value, hit: usize) -> Value {
    match (method.as_str(), path) {
        ("POST", "/v1/tokens/exchange") => json!({ "token": "acc_1", "expiresIn": 900 }),
        ("GET", "/v1/hosts") => json!({ "hosts": [
            { "id": "hst_1", "name": "edge-1", "address": "203.0.113.10", "state": "ready", "roles": ["edge", "worker"] },
            { "id": "hst_2", "state": "ready", "reboot": { "required": true, "state": null } },
            { "id": "hst_3", "state": "ready", "reboot": { "required": true, "state": "waiting" } },
            { "id": "hst_4", "state": "lost", "reboot": { "required": true, "state": null } }
        ]}),
        ("POST", "/v1/hosts") => {
            json!({ "host": { "id": "hst_1", "team_id": "team_me", "name": body["name"], "state": "bootstrapping" },
                    "enroll_token": null, "enroll_expires_at": null })
        }
        ("GET", "/v1/hosts/hst_1") => {
            json!({ "host": { "id": "hst_1", "state": if hit < 2 { "bootstrapping" } else { "ready" } }, "inventory": null })
        }
        ("GET", "/v1/host-apps/blok-cloud") => {
            json!({ "app": { "id": "happ_1", "name": "blok-cloud" }, "blueprint": { "id": "bp_1", "instances": [
                { "id": "ins_1", "state": "running", "health": if hit < 2 { "starting" } else { "healthy" } }] } })
        }
        ("GET", "/auth/signup") => json!({ "open": true, "first_run": true, "mode": "closed" }),
        ("POST", "/auth/signup" | "/auth/login") => json!({ "token": "acc_owner" }),
        ("POST", "/v1/tokens") => json!({ "token": "bkc_made" }),
        ("PATCH", _) => body.clone(),
        ("GET", "/ready") => json!({ "ready": true }),
        _ => json!({ "ok": true }),
    }
}

async fn handle(
    State(mock): State<Mock>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> axum::Json<Value> {
    let body: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let path = uri.path().to_owned();
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let hit = mock.hits.lock().map_or(1, |mut h| {
        let n = h.entry(format!("{method} {path}")).or_insert(0);
        *n += 1;
        *n
    });
    if let Ok(mut seen) = mock.seen.lock() {
        seen.push((method.to_string(), path.clone(), body.clone(), auth));
    }
    axum::Json(answer(&method, &path, &body, hit))
}

/// Starts the mock on a loopback port: its URL and what it records.
pub(crate) async fn mock() -> Result<(String, Mock), Box<dyn std::error::Error>> {
    let state = Mock::default();
    let app = Router::new().fallback(handle).with_state(state.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}", listener.local_addr()?);
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Ok((url, state))
}

/// A fresh scratch folder for one test.
/// An empty folder of its own per call: tests that run at once may ask for the same `name`.
pub(crate) fn scratch(name: &str) -> Result<PathBuf, std::io::Error> {
    static CALLS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let call = CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("blokctl-{name}-{}-{call}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn key_file(dir: &Path, text: &str) -> Result<PathBuf, std::io::Error> {
    let path = dir.join("id_test");
    std::fs::write(&path, text)?;
    Ok(path)
}

fn add(key: Option<PathBuf>, roles: &[&str]) -> HostAdd {
    HostAdd {
        name: "edge-1".into(),
        address: "203.0.113.10".into(),
        ssh_user: "root".into(),
        ssh_port: 22,
        ssh_key: key,
        no_ssh: false,
        roles: roles.iter().map(|r| (*r).to_owned()).collect(),
        team: Some("team_1".into()),
    }
}

const KEY: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----\n";

#[test]
fn the_host_body_has_the_api_shape() -> Result<(), BlokError> {
    let body = host_body(&add(None, &["Worker", "edge", "worker"]), Some(KEY))?;
    assert_eq!(
        body,
        json!({ "name": "edge-1", "address": "203.0.113.10", "ssh_user": "root", "ssh_port": 22,
                "ssh_key": KEY, "roles": ["worker", "edge"], "team_id": "team_1" })
    );
    assert_eq!(
        host_body(&add(None, &[]), None)?["roles"],
        json!(["edge", "worker", "builder"])
    );
    assert_eq!(
        host_body(&add(None, &["sandbox"]), None)?["roles"],
        json!(["sandbox"])
    );
    assert!(host_body(&add(None, &["router"]), None).is_err());
    Ok(())
}

#[test]
fn a_host_without_ssh_prints_what_to_run_on_it() {
    let host = json!({ "name": "edge-1", "id": "hst_1", "state": "bootstrapping" });
    let by_hand = added(
        &json!({ "host": host, "enroll_token": "bke_x", "install_command": "curl .. | sh blok-host.sh" }),
    );
    assert!(
        by_hand.contains("\n\n  curl .. | sh blok-host.sh\n\n"),
        "{by_hand}"
    );
    let older = added(&json!({ "host": host, "enroll_token": "bke_x" }));
    assert!(
        older.contains("blokctl agent enroll") && older.contains("bke_x"),
        "{older}"
    );
    let ssh = added(&json!({ "host": host, "enroll_token": null, "install_command": null }));
    assert!(ssh.contains("over SSH now"), "{ssh}");
}

#[test]
fn a_public_key_is_refused() -> Result<(), Box<dyn std::error::Error>> {
    let dir = scratch("hosts-key")?;
    let public = key_file(&dir, "ssh-ed25519 AAAA me@host\n")?;
    assert!(read_private_key(&public).is_err());
    let private = key_file(&dir, KEY)?;
    assert_eq!(read_private_key(&private)?, KEY);
    Ok(())
}

#[test]
fn scale_bodies_are_checked() -> Result<(), BlokError> {
    let body = scale_body(&Scale {
        min: 1,
        max: 4,
        target_inflight: Some(20.0),
    })?;
    assert_eq!(
        body,
        json!({ "instances_min": 1, "instances_max": 4, "target_inflight": 20.0 })
    );
    let unset = scale_body(&Scale {
        min: 0,
        max: 2,
        target_inflight: None,
    })?;
    assert_eq!(unset["target_inflight"], Value::Null);
    assert!(
        scale_body(&Scale {
            min: 3,
            max: 2,
            target_inflight: None
        })
        .is_err()
    );
    assert!(
        scale_body(&Scale {
            min: 0,
            max: 0,
            target_inflight: None
        })
        .is_err()
    );
    assert!(
        scale_body(&Scale {
            min: 0,
            max: 1,
            target_inflight: Some(0.0)
        })
        .is_err()
    );
    Ok(())
}

#[test]
fn ids_cannot_change_the_route() {
    assert!(segment("hst_7a1").is_ok());
    for bad in ["", "../x", "a/b", "a?b", "a#b", "a b", "%2e"] {
        assert!(segment(bad).is_err(), "{bad}");
    }
}

#[test]
fn the_table_lists_each_host() {
    let table = hosts_table(&host_list(&json!({ "hosts": [
        { "id": "hst_1", "name": "edge-1", "address": "203.0.113.10", "state": "ready", "roles": ["edge", "worker"] }
    ]})));
    assert!(table.starts_with("ID "));
    assert!(table.contains("hst_1"));
    assert!(table.contains("edge,worker"));
    assert!(hosts_table(&[]).contains("No hosts yet"));
    let says = |state: &str, reboot: Value| state_of(&json!({ "state": state, "reboot": reboot }));
    assert_eq!(says("ready", Value::Null), "ready");
    assert_eq!(
        says("ready", json!({ "required": false, "state": null })),
        "ready"
    );
    assert_eq!(
        says("ready", json!({ "required": true, "state": null })),
        "ready, needs reboot"
    );
    assert_eq!(
        says("ready", json!({ "required": true, "state": "waiting" })),
        "ready, reboots next"
    );
    assert_eq!(
        says("draining", json!({ "required": true, "state": "draining" })),
        "draining to reboot"
    );
    assert_eq!(
        says(
            "draining",
            json!({ "required": true, "state": "rebooting" })
        ),
        "rebooting"
    );
    assert_eq!(host_list(&json!([{ "id": "a" }])).len(), 1);
}

#[tokio::test]
async fn each_command_calls_its_route() -> Result<(), Box<dyn std::error::Error>> {
    let (url, mock) = mock().await?;
    let dir = scratch("hosts-calls")?;
    let key = key_file(&dir, KEY)?;
    let mut api = Api::with_token(&url, "bkc_test").await?;
    let host = add_host(&mut api, &add(Some(key), &["edge"])).await?;
    assert_eq!(host["id"], "hst_1");
    drain_host(&mut api, "hst_1").await?;
    let ask = Reboot::Ask {
        allow_downtime: true,
    };
    reboot_host(&mut api, "hst_1", ask).await?;
    reboot_host(&mut api, "hst_1", Reboot::Cancel).await?;
    assert_eq!(to_reboot(&mut api, None).await?, ["hst_2"]);
    remove_host(&mut api, "hst_1").await?;
    let scale = Scale {
        min: 1,
        max: 3,
        target_inflight: None,
    };
    scale_app(&mut api, "shop", &scale).await?;
    let seen = mock.requests();
    let routes: Vec<(&str, &str)> = seen
        .iter()
        .map(|(m, p, _, _)| (m.as_str(), p.as_str()))
        .collect();
    assert_eq!(
        routes,
        [
            ("POST", "/v1/tokens/exchange"),
            ("POST", "/v1/hosts"),
            ("POST", "/v1/hosts/hst_1/drain"),
            ("POST", "/v1/hosts/hst_1/reboot"),
            ("DELETE", "/v1/hosts/hst_1/reboot"),
            ("GET", "/v1/hosts"),
            ("DELETE", "/v1/hosts/hst_1"),
            ("PATCH", "/v1/host-apps/shop"),
        ]
    );
    assert_eq!(seen[0].2, json!({ "token": "bkc_test" }));
    assert_eq!(seen[1].2["ssh_key"], KEY);
    assert_eq!(seen[1].2["roles"], json!(["edge"]));
    assert_eq!(seen[3].2, json!({ "allow_downtime": true }));
    assert!(
        seen[1..]
            .iter()
            .all(|(_, _, _, auth)| auth == "Bearer acc_1")
    );
    assert_eq!(seen[7].2["instances_max"], 3);
    Ok(())
}

#[test]
fn a_reboot_names_one_host_or_all_that_wait() {
    use clap::Parser as _;
    let cloud = |args: &[&str]| {
        crate::Cli::try_parse_from(["blokctl", "cloud"].iter().chain(args).copied())
    };
    assert!(cloud(&["hosts", "reboot", "hst_1", "--allow-downtime"]).is_ok());
    assert!(cloud(&["hosts", "reboot", "--waiting"]).is_ok());
    for bad in [
        &["hosts", "reboot"][..],
        &["hosts", "reboot", "hst_1", "--waiting"],
        &["hosts", "reboot", "hst_1", "--cancel", "--allow-downtime"],
    ] {
        assert!(cloud(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn the_cli_parses_hosts_scale_and_bootstrap() -> Result<(), clap::Error> {
    use clap::Parser as _;

    use crate::{Cli, CloudAction, Command, HostsAction};
    let cloud = |args: &[&str]| -> Result<CloudAction, clap::Error> {
        let argv = ["blokctl", "cloud"].iter().chain(args).copied();
        match Cli::try_parse_from(argv)?.command {
            Command::Cloud { action } => Ok(action),
            _ => Err(clap::Error::new(clap::error::ErrorKind::InvalidSubcommand)),
        }
    };
    let add = cloud(&[
        "hosts",
        "add",
        "edge-1",
        "--address",
        "203.0.113.10",
        "--roles",
        "edge,worker",
        "--json",
    ])?;
    assert!(matches!(
        add,
        CloudAction::Hosts { action: HostsAction::Add { ref name, ref ssh_user, ssh_port: 22, ref roles, json: true, .. } }
            if name == "edge-1" && ssh_user == "root" && roles == &["edge", "worker"]
    ));
    assert!(matches!(
        cloud(&["hosts", "rm", "hst_1"])?,
        CloudAction::Hosts {
            action: HostsAction::Rm { .. }
        }
    ));
    let scale = cloud(&[
        "scale",
        "shop",
        "--min",
        "1",
        "--max",
        "4",
        "--target-inflight",
        "15",
    ])?;
    assert!(
        matches!(scale, CloudAction::Scale(crate::ScaleArgs { min: 1, max: 4, target_inflight: Some(t), .. }) if (t - 15.0).abs() < f64::EPSILON)
    );
    let boot = cloud(&[
        "bootstrap",
        "--host",
        "root@1.2.3.4",
        "--ssh-key",
        "k",
        "--control-plane",
        "cp",
    ])?;
    assert!(matches!(
        boot,
        CloudAction::Bootstrap(crate::BootstrapArgs { ref image, ref app, db: None, ssh_port: 22, .. })
            if image == crate::commands::cloud_bootstrap::DEFAULT_IMAGE && app == "blok-cloud"
    ));
    assert!(cloud(&["scale", "shop", "--min", "1"]).is_err());
    Ok(())
}
