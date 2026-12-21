//! ACME without a CA (P1-4): the store, challenge answers on both listeners, a restart serving
//! from disk and the backoff when the CA cannot be reached. `acme_pebble.rs` orders for real.

#![allow(clippy::unwrap_used)]

mod acme_support;

use std::sync::Arc;
use std::time::Duration;

use acme_support::{
    BoxResult, get, handshake, http1_over, served_leaf, stored_leaf, temp_dir, wait_for,
};
use blok_router::acme::{
    ACME_TLS_ALPN, AcmeConfig, AcmeError, AcmeManager, AlpnChallengeCert, CertStore,
    ChallengeStore, MemoryChallenges, StoredCert, validity,
};
use blok_router::{
    CertTable, Proxy, ProxyConfig, RouteTable, TlsCerts, serve, serve_redirect, serve_tls,
};
use http::StatusCode;
use rcgen::{CertificateParams, ExtendedKeyUsagePurpose, KeyPair, date_time_ymd};
use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

/// A self-signed server certificate for `names`, valid until the end of `until_year`.
fn stored(names: &[&str], until_year: i32) -> StoredCert {
    let key = KeyPair::generate().unwrap();
    let owned: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
    let mut params = CertificateParams::new(owned.clone()).unwrap();
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    params.not_before = date_time_ymd(2020, 1, 1);
    params.not_after = date_time_ymd(until_year, 12, 31);
    let cert = params.self_signed(&key).unwrap();
    StoredCert {
        names: owned,
        chain_pem: cert.pem(),
        key_pem: key.serialize_pem(),
    }
}

/// A directory URL nothing answers: a port bound and released.
async fn dead_directory() -> BoxResult<String> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let port = listener.local_addr()?.port();
    drop(listener);
    Ok(format!("https://127.0.0.1:{port}/dir"))
}

fn proxy() -> Proxy {
    Proxy::new(RouteTable::new(), ProxyConfig::default())
}

#[cfg(unix)]
fn mode(path: &std::path::Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
#[cfg(unix)]
fn the_store_writes_private_files_atomically_and_reads_them_back() -> TestResult {
    let dir = temp_dir("store");
    let store = CertStore::open(&dir)?;
    assert_eq!(mode(&dir), 0o700);
    assert_eq!(mode(&dir.join("certs")), 0o700);
    assert_eq!(store.load_account_key()?, None);
    store.save_account_key("-----BEGIN PRIVATE KEY-----\n")?;
    assert_eq!(mode(&dir.join("account.key.pem")), 0o600);

    let first = stored(&["a.test", "www.a.test"], 2099);
    store.save(&first)?;
    let path = dir.join("certs/a.test.json");
    assert_eq!(mode(&path), 0o600);
    // A crash between write and rename leaves a temporary file: never read as a certificate.
    std::fs::write(dir.join("certs/b.test.tmp"), b"half a write")?;
    std::fs::write(dir.join("certs/broken.json"), b"{not json")?;
    assert_eq!(store.load_all()?, vec![first.clone()]);

    let second = stored(&["a.test", "www.a.test"], 2098);
    store.save(&second)?;
    assert_eq!(
        store.load_all()?,
        vec![second],
        "the same first name replaces the file"
    );
    assert!(!dir.join("certs/a.test.tmp").exists());
    Ok(())
}

#[test]
fn the_validity_window_is_read_from_the_leaf() {
    let cert = stored(&["v.test"], 2099);
    let (not_before, not_after) = validity(&stored_leaf(&cert)).unwrap();
    assert_eq!(not_before, 1_577_836_800); // 2020-01-01
    assert_eq!(not_after, 4_102_358_400); // 2099-12-31
}

#[tokio::test]
async fn a_restart_serves_from_the_store_before_any_order() -> TestResult {
    let dir = temp_dir("restart");
    let kept = stored(&["restart.test"], 2099);
    let expired = stored(&["old.test"], 2021);
    let store = CertStore::open(&dir)?;
    store.save(&kept)?;
    store.save(&expired)?;
    store.save(&stored(&["unlisted.test"], 2099))?;

    let certs = TlsCerts::default();
    let domains = vec![vec!["restart.test".to_owned()], vec!["old.test".to_owned()]];
    let config = AcmeConfig::new(dead_directory().await?, &dir, domains);
    let acme = AcmeManager::new(config, certs.clone(), &proxy())?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(serve_tls(listener, proxy(), certs.clone()));

    let tls = handshake(addr, "restart.test", &[b"http/1.1"]).await?;
    assert_eq!(served_leaf(&tls), Some(stored_leaf(&kept)));
    let status = acme.status();
    assert_eq!(status[0].names, ["restart.test"]);
    assert_eq!(status[0].not_after, Some(4_102_358_400));
    assert_eq!(status[0].last_error, None);
    assert!(status[0].renew_at > Some(0));
    // An expired certificate on disk is not served: the manager will order a new one.
    assert_eq!(status[1].not_after, None);
    assert!(status[1].last_error.as_deref().unwrap().contains("expired"));
    assert!(handshake(addr, "old.test", &[]).await.is_err());
    assert!(handshake(addr, "unlisted.test", &[]).await.is_err());
    Ok(())
}

#[tokio::test]
async fn an_unreachable_ca_is_retried_with_backoff_and_reported() -> TestResult {
    let dir = temp_dir("down");
    let mut config = AcmeConfig::new(
        dead_directory().await?,
        &dir,
        vec![vec!["down.test".into()]],
    );
    config.retry_initial = Duration::from_millis(100);
    config.retry_max = Duration::from_millis(400);
    let acme = AcmeManager::new(config, TlsCerts::default(), &proxy())?;
    let task = acme.spawn();
    let status = wait_for(
        || acme.status(),
        Duration::from_secs(20),
        |s| s.failures >= 3,
    )
    .await?;
    task.abort();
    assert!(status.last_error.as_deref().unwrap().starts_with("ACME:"));
    assert!(status.retry_at.is_some());
    assert_eq!(status.not_after, None);
    // The account key was saved before the CA was first asked.
    assert!(dir.join("account.key.pem").exists());
    Ok(())
}

#[test]
fn configs_the_manager_cannot_serve_are_refused() {
    let new = |url: &str, domains: Vec<Vec<&str>>| {
        let domains = domains
            .into_iter()
            .map(|set| set.into_iter().map(str::to_owned).collect())
            .collect();
        let config = AcmeConfig::new(url, temp_dir("config"), domains);
        AcmeManager::new(config, TlsCerts::default(), &proxy()).map(|_| ())
    };
    let url = "https://ca.test/dir";
    let refused = |r: Result<(), AcmeError>| matches!(r, Err(AcmeError::Config(_)));
    assert!(refused(new(url, vec![vec!["*.a.test"]])));
    assert!(refused(new(url, vec![vec!["a.test"], vec!["A.test"]])));
    assert!(refused(new(url, vec![vec![]])));
    assert!(refused(new(url, vec![vec!["not a host"]])));
    assert!(refused(new("http://ca.test/dir", vec![vec!["a.test"]])));
    assert!(new(url, vec![vec!["a.test", "b.test"]]).is_ok());
}

#[tokio::test]
async fn http01_is_answered_on_plain_listeners_before_routing() -> TestResult {
    let proxy = proxy();
    let store = Arc::new(MemoryChallenges::new());
    store.put_http01("tok-1", "tok-1.thumbprint")?;
    proxy.set_acme_challenges(store.clone());
    let plain = TcpListener::bind("127.0.0.1:0").await?;
    let redirect = TcpListener::bind("127.0.0.1:0").await?;
    let (plain_addr, redirect_addr) = (plain.local_addr()?, redirect.local_addr()?);
    tokio::spawn(serve(plain, proxy.clone()));
    tokio::spawn(serve_redirect(redirect, proxy.clone(), 443));

    for addr in [plain_addr, redirect_addr] {
        let tcp = tokio::net::TcpStream::connect(addr).await?;
        let (mut send, conn) =
            hyper::client::conn::http1::handshake(hyper_util::rt::TokioIo::new(tcp)).await?;
        tokio::spawn(conn);
        let req = |path: &str| {
            http::Request::get(path)
                .header("host", "unrouted.test")
                .body(http_body_util::Empty::<bytes::Bytes>::new())
        };
        let response = send
            .send_request(req("/.well-known/acme-challenge/tok-1")?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let body = http_body_util::BodyExt::collect(response.into_body())
            .await?
            .to_bytes();
        assert_eq!(&body[..], b"tok-1.thumbprint");
        // An unknown token is not the router's: it goes on as any request (no route here).
        let response = send
            .send_request(req("/.well-known/acme-challenge/other")?)
            .await?;
        assert_eq!(response.status(), StatusCode::MISDIRECTED_REQUEST);
    }
    store.remove_http01("tok-1");
    assert_eq!(store.http01("tok-1"), None);
    Ok(())
}

#[tokio::test]
async fn tls_alpn01_is_answered_by_the_resolver_and_the_connection_closed() -> TestResult {
    let site = stored(&["alpn.test"], 2099);
    let certs = TlsCerts::new(CertTable::new().with_cert(&site.entry())?);
    let store = Arc::new(MemoryChallenges::new());
    let challenge = AlpnChallengeCert::generate("alpn.test", &[7u8; 32])?;
    store.put_tls_alpn01("ALPN.test", &challenge)?;
    certs.set_acme_challenges(store.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let proxy = proxy();
    tokio::spawn(serve_tls(listener, proxy, certs));

    let mut tls = handshake(addr, "alpn.test", &[ACME_TLS_ALPN]).await?;
    assert_eq!(served_leaf(&tls), Some(challenge.cert_der.clone()));
    assert_eq!(tls.get_ref().1.alpn_protocol(), Some(ACME_TLS_ALPN));
    // The acmeIdentifier extension (1.3.6.1.5.5.7.1.31) carries the digest.
    let oid = [0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x01, 0x1f];
    assert!(challenge.cert_der.windows(oid.len()).any(|w| w == oid));
    let mut buf = [0u8; 16];
    let read = tokio::time::timeout(Duration::from_secs(5), tls.read(&mut buf)).await?;
    assert!(
        matches!(read, Ok(0) | Err(_)),
        "the server closes after the handshake"
    );

    // Ordinary clients still get the site's certificate and an HTTP connection.
    let tls = handshake(addr, "alpn.test", &[b"http/1.1"]).await?;
    assert_eq!(served_leaf(&tls), Some(stored_leaf(&site)));
    let mut send = http1_over(tls).await?;
    let (status, _) = get(&mut send, "alpn.test", "/").await?;
    assert_eq!(status, StatusCode::MISDIRECTED_REQUEST);

    // No pending challenge: a validator gets no handshake, never the site's certificate.
    store.remove_tls_alpn01("alpn.test");
    assert!(
        handshake(addr, "alpn.test", &[ACME_TLS_ALPN])
            .await
            .is_err()
    );
    Ok(())
}
