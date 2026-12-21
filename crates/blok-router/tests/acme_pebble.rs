//! ACME against Pebble, Let's Encrypt's test CA (P1-4): HTTP-01 and TLS-ALPN-01 orders answered
//! by the router's own listeners, a forced renewal swapping the table under an open connection,
//! a CA that is down and then back, and a restart serving from the store.
//!
//! Gated: `BLOK_TEST_PEBBLE=1` with Pebble running (`scripts/edge-pebble-test.sh` starts it and
//! runs these). Pebble's VA must resolve the `*.blok.test` names below to 127.0.0.1 and connect
//! to `BLOK_TEST_PEBBLE_HTTP_PORT` (5002) and `BLOK_TEST_PEBBLE_TLS_PORT` (5001).

#![allow(clippy::unwrap_used, clippy::panic)]

mod acme_support;

use std::net::SocketAddr;
use std::time::Duration;

use acme_support::{
    BoxResult, get, handshake, http1_over, served_leaf, stored_leaf, temp_dir, wait_for,
};
use blok_router::acme::{AcmeConfig, AcmeManager, CertStore, ChallengeKind, StoredCert};
use blok_router::{Proxy, ProxyConfig, RouteTable, TlsCerts, serve, serve_tls};
use http::StatusCode;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

/// The challenge ports are shared: one test at a time.
static SERIAL: Mutex<()> = Mutex::const_new(());
const ISSUE_WAIT: Duration = Duration::from_secs(90);

struct Pebble {
    directory: String,
    ca_pem: Vec<u8>,
    http_port: u16,
    tls_port: u16,
}

fn pebble() -> Option<Pebble> {
    if std::env::var("BLOK_TEST_PEBBLE").as_deref() != Ok("1") {
        eprintln!("skip: set BLOK_TEST_PEBBLE=1 (scripts/edge-pebble-test.sh)");
        return None;
    }
    let env =
        |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.to_owned());
    let ca = env("BLOK_TEST_PEBBLE_CA", "/tmp/pebble.minica.pem");
    Some(Pebble {
        directory: env("BLOK_TEST_PEBBLE_DIRECTORY", "https://localhost:14000/dir"),
        ca_pem: std::fs::read(&ca).unwrap_or_else(|err| panic!("{ca}: {err}")),
        http_port: env("BLOK_TEST_PEBBLE_HTTP_PORT", "5002").parse().unwrap(),
        tls_port: env("BLOK_TEST_PEBBLE_TLS_PORT", "5001").parse().unwrap(),
    })
}

impl Pebble {
    fn config(&self, name: &str, names: &[&str], challenge: ChallengeKind) -> AcmeConfig {
        let domains = vec![names.iter().map(|n| (*n).to_owned()).collect()];
        let mut config = AcmeConfig::new(&self.directory, temp_dir(name), domains);
        config.challenge = challenge;
        config.contact_email = Some("ops@blok.test".to_owned());
        config.ca_roots_pem = Some(self.ca_pem.clone());
        config.retry_initial = Duration::from_millis(200);
        config.retry_max = Duration::from_secs(2);
        config.order_timeout = Duration::from_secs(30);
        config
    }
}

/// The router's two listeners on the ports Pebble's VA connects to.
struct Edge {
    tls_addr: SocketAddr,
    certs: TlsCerts,
    proxy: Proxy,
    tasks: Vec<JoinHandle<()>>,
}

impl Edge {
    async fn start(pebble: &Pebble) -> BoxResult<Self> {
        let proxy = Proxy::new(RouteTable::new(), ProxyConfig::default());
        let certs = TlsCerts::default();
        let plain = TcpListener::bind(("127.0.0.1", pebble.http_port)).await?;
        let tls = TcpListener::bind(("127.0.0.1", pebble.tls_port)).await?;
        let tls_addr = tls.local_addr()?;
        let tasks = vec![
            tokio::spawn(serve(plain, proxy.clone())),
            tokio::spawn({
                let (proxy, certs) = (proxy.clone(), certs.clone());
                async move {
                    let _ = serve_tls(tls, proxy, certs).await;
                }
            }),
        ];
        Ok(Self {
            tls_addr,
            certs,
            proxy,
            tasks,
        })
    }

    /// Stops both listeners and waits until their ports are free again.
    async fn stop(mut self) {
        for task in std::mem::take(&mut self.tasks) {
            task.abort();
            let _ = task.await;
        }
    }
}

/// A test that fails still frees the ports for the next one.
impl Drop for Edge {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
    }
}

fn only_stored(config: &AcmeConfig) -> BoxResult<StoredCert> {
    let mut all = CertStore::open(&config.store_dir)?.load_all()?;
    assert_eq!(all.len(), 1, "one certificate in the store");
    Ok(all.remove(0))
}

/// Issues the configured certificate on `edge`, returns the manager, its task and what it stored.
async fn issue(
    edge: &Edge,
    config: &AcmeConfig,
) -> BoxResult<(AcmeManager, JoinHandle<()>, StoredCert)> {
    let acme = AcmeManager::new(config.clone(), edge.certs.clone(), &edge.proxy)?;
    let task = acme.spawn();
    let status = wait_for(|| acme.status(), ISSUE_WAIT, |s| s.issued >= 1).await?;
    assert_eq!(status.last_error, None);
    let (nb, na) = (status.not_before.unwrap(), status.not_after.unwrap());
    assert_eq!(status.renew_at, Some(nb + (na - nb) * 2 / 3));
    Ok((acme, task, only_stored(config)?))
}

#[tokio::test]
async fn http01_order_is_answered_by_the_proxy_and_served() -> TestResult {
    let Some(pebble) = pebble() else {
        return Ok(());
    };
    let _serial = SERIAL.lock().await;
    let edge = Edge::start(&pebble).await?;
    let config = pebble.config("pebble-http", &["http01.blok.test"], ChallengeKind::Http01);
    let (_acme, task, stored) = issue(&edge, &config).await?;
    assert!(
        stored.chain_pem.matches("BEGIN CERTIFICATE").count() >= 2,
        "leaf and intermediate"
    );
    let tls = handshake(edge.tls_addr, "http01.blok.test", &[b"http/1.1"]).await?;
    assert_eq!(served_leaf(&tls), Some(stored_leaf(&stored)));
    task.abort();
    edge.stop().await;
    Ok(())
}

#[tokio::test]
async fn tls_alpn01_order_is_answered_by_the_resolver_and_served() -> TestResult {
    let Some(pebble) = pebble() else {
        return Ok(());
    };
    let _serial = SERIAL.lock().await;
    let edge = Edge::start(&pebble).await?;
    let names = ["alpn.blok.test", "www.alpn.blok.test"];
    let config = pebble.config("pebble-alpn", &names, ChallengeKind::TlsAlpn01);
    let (_acme, task, stored) = issue(&edge, &config).await?;
    for name in names {
        let tls = handshake(edge.tls_addr, name, &[b"h2"]).await?;
        assert_eq!(served_leaf(&tls), Some(stored_leaf(&stored)), "{name}");
    }
    task.abort();
    edge.stop().await;
    Ok(())
}

#[tokio::test]
async fn a_forced_renewal_swaps_the_table_without_dropping_open_connections() -> TestResult {
    let Some(pebble) = pebble() else {
        return Ok(());
    };
    let _serial = SERIAL.lock().await;
    let edge = Edge::start(&pebble).await?;
    let config = pebble.config("pebble-renew", &["renew.blok.test"], ChallengeKind::Http01);
    let (acme, task, first) = issue(&edge, &config).await?;

    let open = handshake(edge.tls_addr, "renew.blok.test", &[b"http/1.1"]).await?;
    assert_eq!(served_leaf(&open), Some(stored_leaf(&first)));
    let mut send = http1_over(open).await?;
    assert_eq!(
        get(&mut send, "renew.blok.test", "/").await?.0,
        StatusCode::MISDIRECTED_REQUEST
    );

    assert!(acme.force_renewal("renew.blok.test"));
    assert!(!acme.force_renewal("unknown.blok.test"));
    wait_for(|| acme.status(), ISSUE_WAIT, |s| s.issued >= 2).await?;
    let second = only_stored(&config)?;
    assert_ne!(
        stored_leaf(&second),
        stored_leaf(&first),
        "a new certificate on disk"
    );

    // The connection opened before the swap still serves requests…
    assert_eq!(
        get(&mut send, "renew.blok.test", "/").await?.0,
        StatusCode::MISDIRECTED_REQUEST
    );
    // …and new handshakes get the new certificate, without a restart.
    let fresh = handshake(edge.tls_addr, "renew.blok.test", &[b"http/1.1"]).await?;
    assert_eq!(served_leaf(&fresh), Some(stored_leaf(&second)));
    task.abort();
    edge.stop().await;
    Ok(())
}

/// Forwards every connection on `listener` to `target`.
async fn forward(listener: TcpListener, target: SocketAddr) {
    while let Ok((mut client, _)) = listener.accept().await {
        tokio::spawn(async move {
            if let Ok(mut upstream) = TcpStream::connect(target).await {
                let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
            }
        });
    }
}

#[tokio::test]
async fn a_ca_that_is_down_is_retried_with_backoff_until_it_is_back() -> TestResult {
    let Some(pebble) = pebble() else {
        return Ok(());
    };
    let _serial = SERIAL.lock().await;
    let edge = Edge::start(&pebble).await?;
    // The CA's address: a port nothing listens on yet, later forwarded to Pebble.
    let parked = TcpListener::bind("127.0.0.1:0").await?;
    let port = parked.local_addr()?.port();
    drop(parked);
    let pebble_port = pebble
        .directory
        .split(':')
        .nth(2)
        .and_then(|p| p.split('/').next());
    let target: SocketAddr = format!("127.0.0.1:{}", pebble_port.unwrap()).parse()?;
    let mut config = pebble.config("pebble-down", &["down.blok.test"], ChallengeKind::Http01);
    config.directory_url = format!("https://localhost:{port}/dir");

    let acme = AcmeManager::new(config.clone(), edge.certs.clone(), &edge.proxy)?;
    let task = acme.spawn();
    let down = wait_for(|| acme.status(), ISSUE_WAIT, |s| s.failures >= 2).await?;
    assert!(down.last_error.is_some());
    assert_eq!(down.not_after, None);

    let forwarder = tokio::spawn(forward(
        TcpListener::bind(("127.0.0.1", port)).await?,
        target,
    ));
    let back = wait_for(|| acme.status(), ISSUE_WAIT, |s| s.issued >= 1).await?;
    assert_eq!((back.failures, back.last_error), (0, None));
    let tls = handshake(edge.tls_addr, "down.blok.test", &[b"http/1.1"]).await?;
    assert_eq!(served_leaf(&tls), Some(stored_leaf(&only_stored(&config)?)));
    task.abort();
    forwarder.abort();
    edge.stop().await;
    Ok(())
}

#[tokio::test]
async fn a_restart_serves_the_issued_certificate_from_the_store() -> TestResult {
    let Some(pebble) = pebble() else {
        return Ok(());
    };
    let _serial = SERIAL.lock().await;
    let edge = Edge::start(&pebble).await?;
    let config = pebble.config(
        "pebble-restart",
        &["restart.blok.test"],
        ChallengeKind::Http01,
    );
    let (_acme, task, stored) = issue(&edge, &config).await?;
    task.abort();
    let _ = task.await;
    edge.stop().await;

    // A new process: a fresh table, the CA unreachable, only the store to go on.
    let edge = Edge::start(&pebble).await?;
    let mut offline = config.clone();
    offline.directory_url = "https://127.0.0.1:9/dir".to_owned();
    let acme = AcmeManager::new(offline, edge.certs.clone(), &edge.proxy)?;
    let task = acme.spawn();
    let tls = handshake(edge.tls_addr, "restart.blok.test", &[b"http/1.1"]).await?;
    assert_eq!(served_leaf(&tls), Some(stored_leaf(&stored)));
    let status = &acme.status()[0];
    assert_eq!(
        (status.issued, status.failures, status.last_error.clone()),
        (0, 0, None)
    );
    task.abort();
    edge.stop().await;
    Ok(())
}
