//! BLOK's edge (P1-7, CLOUD-46): `edge.json` parsing and checks, a watched file swapped without
//! a restart (an invalid one refused, the old table kept), `blok.json` `"edge"` in front of an
//! app over TLS with :80 redirecting, and `blokctl check` catching a bad `edge` section.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../blok-router/tests/support/certs.rs"]
#[allow(dead_code)]
mod certs;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

#[cfg(unix)]
use blok_cli::commands::edge::admin::spawn_admin;
use blok_cli::commands::edge::{
    Edge, EdgeMode, check_report, load_edge_file, plan_project_edge, spawn_watch, start_for_serve,
};
use bytes::Bytes;
use certs::{Key, Spec, self_signed};
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper::service::service_fn;
use hyper::{Request, Response};
use hyper_util::rt::TokioIo;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use serde_json::{Value, json};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_rustls::TlsConnector;

type BoxResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// A fake app answering `<name> proto=<X-Forwarded-Proto> path=<path>`.
async fn spawn_app(name: &'static str) -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let service = service_fn(move |req: Request<Incoming>| async move {
                    let proto = req
                        .headers()
                        .get("x-forwarded-proto")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or("-")
                        .to_owned();
                    let body = format!("{name} proto={proto} path={}", req.uri().path());
                    Ok::<_, Infallible>(Response::new(Full::new(Bytes::from(body))))
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    Ok(addr)
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .unwrap()
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-edge-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Writes `cert.pem` and `key.pem` (mode 0600) for `dns` into `dir`; returns the cert's DER.
fn write_cert(dir: &Path, dns: &[&str]) -> Vec<u8> {
    let key = Key::generate().unwrap();
    let cert = self_signed(&Spec::leaf(dns[0], dns), &key);
    std::fs::write(dir.join("cert.pem"), cert.pem()).unwrap();
    std::fs::write(dir.join("key.pem"), key.pem()).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir.join("key.pem"), std::fs::Permissions::from_mode(0o600))
            .unwrap();
    }
    cert.der
}

fn write_json(path: &Path, value: &Value) {
    // A new size or a new mtime: either one is a change for the watch.
    std::fs::write(path, serde_json::to_string_pretty(value).unwrap()).unwrap();
}

/// A plain GET with `Host: host`; status, a header and the body.
async fn get(addr: SocketAddr, host: &str, path: &str) -> BoxResult<(u16, String, String)> {
    let stream = TcpStream::connect(addr).await?;
    let (mut send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(conn);
    let req = Request::get(path)
        .header("host", host)
        .body(Empty::<Bytes>::new())?;
    let res = send.send_request(req).await?;
    let status = res.status().as_u16();
    let location = res
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let body = String::from_utf8_lossy(&res.into_body().collect().await?.to_bytes()).into_owned();
    Ok((status, location, body))
}

#[allow(deprecated)] // ring: the provider the workspace builds rustls with.
async fn get_tls(addr: SocketAddr, host: &str, root: &[u8], path: &str) -> BoxResult<String> {
    let mut store = RootCertStore::empty();
    store.add(CertificateDer::from(root.to_vec()))?;
    let config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(store)
            .with_no_client_auth();
    let tcp = TcpStream::connect(addr).await?;
    let tls = TlsConnector::from(Arc::new(config))
        .connect(ServerName::try_from(host.to_owned())?, tcp)
        .await?;
    let (mut send, conn) = hyper::client::conn::http1::handshake(TokioIo::new(tls)).await?;
    tokio::spawn(conn);
    let req = Request::get(path)
        .header("host", host)
        .body(Empty::<Bytes>::new())?;
    let res = send.send_request(req).await?;
    Ok(String::from_utf8_lossy(&res.into_body().collect().await?.to_bytes()).into_owned())
}

#[test]
fn a_good_edge_file_parses_and_bad_ones_say_why() {
    let dir = temp_dir("parse");
    write_cert(&dir, &["a.test", "*.b.test"]);
    std::fs::create_dir_all(dir.join("www")).unwrap();
    let good = json!({
        "listen": { "https": "127.0.0.1:8443", "http": "127.0.0.1:8080", "admin": "127.0.0.1:9180" },
        "routes": [
            { "hosts": ["a.test"], "upstreams": ["127.0.0.1:3001", "127.0.0.1:3002"], "maxRequestBody": 1024 },
            { "hosts": ["x.b.test"], "static": { "dir": "www" } }
        ],
        "certs": [{ "cert": "cert.pem", "key": "key.pem" }],
        "acme": { "email": "ops@example.com" },
        "drainTimeout": "5s"
    });
    let path = dir.join("edge.json");
    write_json(&path, &good);
    let plan = load_edge_file(&path).unwrap();
    assert_eq!(plan.routes.len(), 2);
    assert_eq!(plan.drain, Duration::from_secs(5));
    // The certificate's own DNS names, read from its subjectAltName, are its hosts.
    assert_eq!(plan.certs[0].entry.hosts, vec!["a.test", "*.b.test"]);
    assert!(plan.certs[0].not_after.is_some());
    assert_eq!(plan.uncovered_hosts(), Vec::<String>::new());

    let refused = |patch: Value, want: &str| {
        let mut file = good.clone();
        let (Some(file_obj), Some(patch_obj)) = (file.as_object_mut(), patch.as_object()) else {
            panic!("objects");
        };
        for (k, v) in patch_obj {
            file_obj.insert(k.clone(), v.clone());
        }
        write_json(&path, &file);
        let err = load_edge_file(&path).unwrap_err();
        assert!(err.contains(want), "{err:?} should mention {want:?}");
    };
    refused(
        json!({ "routes": [{ "hosts": ["bad host"], "upstreams": ["127.0.0.1:1"] }]}),
        "not a hostname",
    );
    refused(
        json!({ "routes": [{ "hosts": ["a.test"], "upstreams": ["no-port"] }]}),
        "invalid upstream",
    );
    refused(
        json!({ "routes": [{ "hosts": ["a.test"] }]}),
        "an upstream or a static folder",
    );
    refused(json!({ "routes": null }), "list the apps");
    refused(
        json!({ "certs": [{ "cert": "missing.pem", "key": "key.pem" }]}),
        "cannot read",
    );
    refused(
        json!({ "certs": [{ "cert": "cert.pem", "key": "key.pem", "hosts": ["other.test"] }]}),
        "does not cover",
    );
    refused(json!({ "acme": { "email": "not-an-email" }}), "acme.email");
    refused(
        json!({ "acme": { "email": "a@b.co", "directory": "http://ca.example/dir" }}),
        "acme.directory",
    );
    refused(json!({ "listen": { "https": "nope" }}), "listen.https");
    refused(json!({ "drainTimeout": "soon" }), "drainTimeout");
    refused(json!({ "rutes": [] }), "unknown field");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn the_watched_file_reroutes_without_a_restart_and_a_bad_edit_keeps_the_old_table()
-> BoxResult<()> {
    let dir = temp_dir("watch");
    let (app_a, app_b) = (spawn_app("app-a").await?, spawn_app("app-b").await?);
    let port = free_port();
    let file = |upstream: SocketAddr| {
        json!({
            "listen": { "http": format!("127.0.0.1:{port}") },
            "routes": [{ "hosts": ["site.test"], "upstreams": [upstream.to_string()] }],
            "drainTimeout": "1s"
        })
    };
    let path = dir.join("edge.json");
    write_json(&path, &file(app_a));
    let edge = Edge::new(
        load_edge_file(&path)?,
        EdgeMode::Standalone,
        Some(path.clone()),
    )?;
    let (stop_tx, stop) = watch::channel(false);
    let tasks = edge.listen(&stop)?;
    let watcher = spawn_watch(edge.clone(), path.clone(), Duration::from_millis(50), stop);
    let addr: SocketAddr = format!("127.0.0.1:{port}").parse()?;
    assert!(get(addr, "site.test", "/").await?.2.starts_with("app-a"));

    write_json(&path, &file(app_b));
    let rerouted = async {
        while !get(addr, "site.test", "/")
            .await
            .is_ok_and(|r| r.2.starts_with("app-b"))
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), rerouted).await?;
    assert!(edge.status().await["lastError"].is_null());

    // An invalid edit is refused with its reason; app-b keeps serving.
    write_json(
        &path,
        &json!({ "listen": { "http": format!("127.0.0.1:{port}") }, "routes": [{ "hosts": ["site.test"], "upstreams": ["nope"] }] }),
    );
    let refused = async {
        while edge.status().await["lastError"].is_null() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), refused).await?;
    let status = edge.status().await;
    assert!(
        status["lastError"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("invalid upstream")
    );
    assert_eq!(
        status["routes"][0]["upstreams"][0]["address"],
        app_b.to_string()
    );
    assert_eq!(status["routes"][0]["upstreams"][0]["reachable"], true);
    assert!(get(addr, "site.test", "/").await?.2.starts_with("app-b"));

    let _ = stop_tx.send(true);
    for task in tasks {
        task.await?;
    }
    watcher.await?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[tokio::test]
async fn serve_with_an_edge_answers_https_and_redirects_http() -> BoxResult<()> {
    let dir = temp_dir("serve");
    let der = write_cert(&dir, &["app.test"]);
    let app = spawn_app("the-app").await?;
    let (https, http) = (free_port(), free_port());
    let section = json!({
        "domains": ["app.test"],
        "listen": "127.0.0.1",
        "httpsPort": https,
        "httpPort": http,
        "certs": [{ "cert": "cert.pem", "key": "key.pem" }]
    });
    let serve = start_for_serve(&dir, Some(&section), "0.0.0.0", app.port())?
        .ok_or("the edge should start")?;
    let tls_addr: SocketAddr = format!("127.0.0.1:{https}").parse()?;
    let plain_addr: SocketAddr = format!("127.0.0.1:{http}").parse()?;

    let body = get_tls(tls_addr, "app.test", &der, "/orders").await?;
    assert_eq!(body, "the-app proto=https path=/orders");
    let (status, location, _) = get(plain_addr, "app.test", "/orders?x=1").await?;
    assert_eq!(
        (status, location.as_str()),
        (308, format!("https://app.test:{https}/orders?x=1").as_str())
    );
    // ACME challenges are never redirected.
    let (status, _, body) = get(plain_addr, "app.test", "/.well-known/acme-challenge/t").await?;
    assert_eq!(status, 200);
    assert!(body.starts_with("the-app"));

    let status = serve.edge.status().await;
    assert_eq!(status["mode"], "serve");
    assert_eq!(status["certificates"][0]["hosts"], json!(["app.test"]));
    assert!(status["certificates"][0]["daysLeft"].as_i64().unwrap_or(0) > 365);
    serve.stop().await;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn check_catches_a_bad_edge_section() {
    let dir = temp_dir("check");
    write_cert(&dir, &["shop.example.com"]);
    let check = |edge: Value| {
        let manifest = json!({ "name": "shop", "version": "0.1.0", "edge": edge });
        write_json(&dir.join("blok.json"), &manifest);
        let mut problems = Vec::new();
        let note = check_report(&dir, &mut problems);
        (problems, note)
    };
    let (problems, note) = check(json!({
        "domains": ["shop.example.com"],
        "certs": [{ "cert": "cert.pem", "key": "key.pem" }]
    }));
    assert!(
        problems.is_empty() && note.is_empty(),
        "{problems:?} {note}"
    );
    let (problems, note) = check(
        json!({ "domains": ["shop.example.com", "www.shop.example.com"], "certs": [{ "cert": "cert.pem", "key": "key.pem" }] }),
    );
    assert_eq!(problems.len(), 0, "{problems:?}");
    assert!(note.contains("www.shop.example.com"), "{note}");
    for (bad, want) in [
        (json!({ "domains": [] }), "edge.domains"),
        (
            json!({ "domains": ["https://shop.example.com"] }),
            "not a hostname",
        ),
        (
            json!({ "domains": ["shop.example.com"], "acme": { "email": "nope" } }),
            "acme.email",
        ),
        (
            json!({ "domains": ["shop.example.com"], "certs": [{ "cert": "gone.pem", "key": "key.pem" }] }),
            "cannot read",
        ),
        (
            json!({ "domains": ["shop.example.com"], "httpsPort": "x" }),
            "blok.json edge",
        ),
    ] {
        let (problems, _) = check(bad);
        assert!(
            problems.len() == 1 && problems[0].contains(want),
            "{problems:?} should mention {want:?}"
        );
    }
    // A cert file that is not a certificate.
    std::fs::write(
        dir.join("junk.pem"),
        "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----\n",
    )
    .unwrap();
    let (problems, _) = check(
        json!({ "domains": ["shop.example.com"], "certs": [{ "cert": "junk.pem", "key": "key.pem" }] }),
    );
    assert!(
        problems.len() == 1 && problems[0].contains("does not parse"),
        "{problems:?}"
    );
    assert!(plan_project_edge(&json!({ "domains": ["a.test"] }), &dir, "127.0.0.1:1").is_ok());
    let _ = std::fs::remove_dir_all(&dir);
}

/// `skipBadCerts`: a certificate that fails its checks, or is not there, is left out and its host
/// is not redirected; without it the same file is refused.
#[test]
fn a_bad_certificate_is_left_out_only_when_the_file_says_so() -> BoxResult<()> {
    let dir = temp_dir("skip-certs");
    write_cert(&dir, &["a.test", "b.test"]);
    let mut file = json!({
        "routes": [
            { "hosts": ["a.test"], "upstreams": ["127.0.0.1:1"], "retryFor": "5s" },
            { "hosts": ["c.test"], "upstreams": [] },
        ],
        "certs": [
            { "cert": "cert.pem", "key": "key.pem" },
            { "cert": "cert.pem", "key": "key.pem", "hosts": ["a.test"] },
            { "cert": "cert.pem", "key": "key.pem", "hosts": ["c.test"] },
            { "cert": "gone.pem", "key": "gone.key", "hosts": ["d.test"] },
        ],
        "responseTimeout": "1h",
    });
    let path = dir.join("edge.json");
    write_json(&path, &file);
    assert!(load_edge_file(&path).is_err());
    file["skipBadCerts"] = json!(true);
    write_json(&path, &file);
    let plan = load_edge_file(&path)?;
    assert_eq!(plan.certs.len(), 1, "one host, one certificate");
    assert_eq!(plan.certs[0].entry.hosts, ["a.test", "b.test"]);
    let skipped: Vec<_> = plan
        .skipped_certs
        .iter()
        .map(|c| c.hosts.join(","))
        .collect();
    assert_eq!(skipped, ["c.test", "d.test"]);
    let redirects: Vec<_> = plan
        .routes
        .iter()
        .map(|r| r.options.redirect_http)
        .collect();
    assert_eq!(redirects, [true, false]);
    assert_eq!(plan.routes[0].options.retry_for, Duration::from_secs(5));
    assert_eq!(plan.response_timeout, Some(Duration::from_hours(1)));
    plan.route_table()?;
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

/// What the control plane sends a host: one app with no certificate yet, one with, one stopped.
#[cfg(unix)]
fn host_edge(plain: SocketAddr, secure: SocketAddr) -> Value {
    let route = |host: &str, upstreams: Vec<String>, cert: Option<&str>| json!({ "host": host, "app": "app_1", "upstreams": upstreams, "certId": cert, "redirectHttp": true });
    json!({
        "routes": [
            route("plain.test", vec![plain.to_string()], Some("crt_pending")),
            route("secure.test", vec![secure.to_string()], Some("crt_1")),
            route("stopped.test", vec![], None),
        ],
        "challenges": [{ "token": "tok", "keyAuthorization": "tok.thumb" }],
    })
}

/// `blokctl edge` on the agent's file, on free ports of its own instead of 80 and 443: `http`, `https`
/// and what to wait for once stopped.
#[cfg(unix)]
fn start_host_edge(
    mut plan: blok_cli::commands::edge::EdgePlan,
    path: PathBuf,
    stop: watch::Receiver<bool>,
) -> BoxResult<(SocketAddr, SocketAddr, Vec<tokio::task::JoinHandle<()>>)> {
    let http = SocketAddr::from(([127, 0, 0, 1], free_port()));
    let https = SocketAddr::from(([127, 0, 0, 1], free_port()));
    (plan.http, plan.https) = (Some(http), Some(https));
    let admin = plan.admin.clone().ok_or("an admin socket")?;
    let edge = Edge::new(plan, EdgeMode::Standalone, Some(path))?;
    let mut tasks = edge.listen(&stop)?;
    tasks.push(spawn_admin(edge, &admin, None, stop)?);
    Ok((http, https, tasks))
}

/// 60 requests to `one` between two readings of the load, none to `two`.
#[cfg(unix)]
async fn check_rps(
    agent: &blok_agent::edge::FileEdge,
    addr: SocketAddr,
    one: SocketAddr,
    two: SocketAddr,
) -> BoxResult<()> {
    use blok_agent::edge::Edge as _;

    let before = agent.upstream_load().await;
    let started = std::time::Instant::now();
    assert!(before[&one.to_string()].rps < 0.001, "no reading before it");
    for _ in 0..60 {
        get(addr, "plain.test", "/").await?;
    }
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let load = agent.upstream_load().await;
    let expected = 60.0 / started.elapsed().as_secs_f64();
    let rps = load[&one.to_string()].rps;
    assert!((rps / expected - 1.0).abs() < 0.1, "{rps}, not {expected}");
    assert!(load[&two.to_string()].rps < 0.001, "none since then");
    let traffic = agent.host_traffic().await.ok_or("no traffic")?;
    let plain = traffic.iter().find(|t| t.host == "plain.test");
    let plain = plain.ok_or("no plain.test")?;
    assert!(plain.requests >= 60 && plain.errors == 0, "{plain:?}");
    Ok(())
}

/// The host agent's edge (CLOUD-209, CLOUD-226): each config it applies is served when `apply`
/// returns, one bad certificate leaves the others served, and what it reads back over the admin
/// socket is each instance's requests in flight and per second.
#[cfg(unix)]
#[tokio::test]
async fn the_agent_drives_the_edge_and_reads_requests_per_second() -> BoxResult<()> {
    use blok_agent::edge::{Edge as _, FileEdge};
    use std::os::unix::fs::PermissionsExt as _;

    let dir = temp_dir("agent");
    let root = write_cert(&dir, &["secure.test"]);
    let (one, two) = (spawn_app("one").await?, spawn_app("two").await?);
    let path = dir.join("edge.json");
    let agent = FileEdge::new(&path)?;
    let cert = |id: &str, host: &str| blok_agent::render::EdgeCert {
        id: id.to_owned(),
        hostnames: vec![host.to_owned()],
        chain_file: dir.join("cert.pem"),
        key_file: dir.join("key.pem"),
    };
    // No edge yet: the file waits for it, and the agent says so.
    let nothing = serde_json::from_value(json!({}))?;
    let why = agent
        .apply(&nothing, &[], &[])
        .await
        .unwrap_err()
        .to_string();
    assert!(why.contains("does not answer"), "{why}");
    assert!(!agent.holds_config().await);

    let plan = load_edge_file(&path)?;
    assert!(plan.routes.is_empty());
    let (stop_tx, stop) = watch::channel(false);
    let (addr, https, tasks) = start_host_edge(plan, path, stop)?;
    let socket = std::fs::metadata(dir.join("edge.sock"))?.permissions();
    assert_eq!(socket.mode() & 0o777, 0o600, "only its owner opens it");
    assert!(agent.holds_config().await);

    // The second certificate does not name its host: only that one is left out.
    let config = serde_json::from_value(host_edge(one, two))?;
    let certs = [
        cert("crt_1", "secure.test"),
        cert("crt_pending", "plain.test"),
    ];
    agent.apply(&config, &certs, &[]).await?;
    let problems = agent.problems();
    assert!(
        matches!(&problems[..], [p] if p.contains("plain.test")),
        "{problems:?}"
    );
    let answer = get_tls(https, "secure.test", &root, "/x").await?;
    assert_eq!(answer, "two proto=https path=/x");
    assert_eq!(get(addr, "stopped.test", "/").await?.0, 503);
    assert_eq!(get(addr, "unknown.test", "/").await?.0, 308);

    // A renewal is a new pair of files, never a change in one the edge reads.
    let copies = || std::fs::read_dir(dir.join("edge-certs")).map(|d| d.flatten().count());
    assert_eq!(copies()?, 4);
    let renewed = write_cert(&dir, &["secure.test"]);
    agent.apply(&config, &certs[..1], &[]).await?;
    assert_eq!((copies()?, agent.problems().len()), (2, 0));
    get_tls(https, "secure.test", &renewed, "/x").await?;
    assert!(get_tls(https, "secure.test", &root, "/x").await.is_err());

    let challenge = "/.well-known/acme-challenge/tok";
    assert_eq!(get(addr, "secure.test", challenge).await?.2, "tok.thumb");
    // No certificate yet: served on :80 instead of redirected to a handshake that fails.
    assert!(get(addr, "plain.test", "/").await?.2.starts_with("one"));
    assert_eq!(get(addr, "secure.test", "/").await?.0, 308);

    check_rps(&agent, addr, one, two).await?;

    let _ = stop_tx.send(true);
    for task in tasks {
        task.await?;
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn an_edge_answers_its_challenges_or_the_files_not_both() -> BoxResult<()> {
    let dir = temp_dir("challenges");
    let path = dir.join("edge.json");
    let mut file =
        json!({ "routes": [], "challenges": [{ "token": "t", "keyAuthorization": "t.k" }] });
    write_json(&path, &file);
    assert_eq!(load_edge_file(&path)?.challenges.len(), 1);
    file["acme"] = json!({ "email": "ops@example.com" });
    write_json(&path, &file);
    let err = load_edge_file(&path).err().unwrap_or_default();
    assert!(err.contains("acme answers its own"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn behind_a_proxy_the_edge_serves_every_host_and_takes_no_domains_or_certs() -> BoxResult<()> {
    let dir = temp_dir("behind");
    let plan = |edge: Value| plan_project_edge(&edge, &dir, "127.0.0.1:1");
    let good = plan(json!({ "behindProxy": true, "drainTimeout": "20s" }))?;
    assert!(good.behind_proxy && good.https.is_none());
    assert!(good.route_table()?.lookup("any.host").is_some());
    for extra in [
        json!({ "domains": ["a.test"] }),
        json!({ "acme": { "email": "ops@example.com" } }),
        json!({ "httpPort": 80 }),
    ] {
        let mut edge = json!({ "behindProxy": true });
        for (key, value) in extra.as_object().into_iter().flatten() {
            edge[key] = value.clone();
        }
        let err = plan(edge).err().unwrap_or_default();
        assert!(err.contains("behindProxy: the proxy in front"), "{err}");
    }
    let none = plan(json!({})).err().unwrap_or_default();
    assert!(none.contains("edge.domains"), "{none}");
    let _ = std::fs::remove_dir_all(&dir);
    Ok(())
}
