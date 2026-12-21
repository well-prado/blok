//! TLS termination end to end (P1-3): real upstreams on 127.0.0.1, the TLS listener in front,
//! `rustls` clients choosing the host by SNI.

mod support;

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use blok_router::{
    CertEntry, CertError, CertTable, Proxy, ProxyConfig, Route, RouteOptions, RouteTable, TlsCerts,
    Upstream, serve_redirect, serve_tls,
};
use bytes::Bytes;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper::client::conn::{http1, http2};
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo};
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, RootCertStore};
use support::certs::{Cert, Key, Spec, self_signed, signed};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;
type BoxResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
const WAIT: Duration = Duration::from_secs(5);

/// A fake app answering `<name> proto=<X-Forwarded-Proto>`.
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

struct Site {
    key: Key,
    cert: Cert,
}

impl Site {
    fn new(cn: &str, dns: &[&str]) -> BoxResult<Self> {
        let key = Key::generate().map_err(|_| "key generation failed")?;
        let cert = self_signed(&Spec::leaf(cn, dns), &key);
        Ok(Self { key, cert })
    }

    fn entry(&self, hosts: &[&str]) -> CertEntry {
        CertEntry {
            hosts: hosts.iter().map(|h| (*h).to_owned()).collect(),
            chain_pem: self.cert.pem(),
            key_pem: self.key.pem(),
        }
    }
}

struct Edge {
    addr: SocketAddr,
    certs: TlsCerts,
    proxy: Proxy,
}

/// Apps `a.test` and `b.test` behind one TLS port, each with its own certificate.
async fn edge(a: &Site, b: &Site) -> BoxResult<Edge> {
    let mut routes = RouteTable::new();
    for (host, name) in [("a.test", "app-a"), ("b.test", "app-b")] {
        let upstream = Upstream::parse(&spawn_app(name).await?.to_string())?;
        routes = routes.with_route(host, Route::new(vec![upstream], RouteOptions::default())?)?;
    }
    let proxy = Proxy::new(routes, ProxyConfig::default());
    let certs = TlsCerts::new(CertTable::from_entries(&[
        a.entry(&["a.test"]),
        b.entry(&["b.test"]),
    ])?);
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(serve_tls(listener, proxy.clone(), certs.clone()));
    Ok(Edge { addr, certs, proxy })
}

#[allow(deprecated)] // ring: the provider the workspace builds rustls with.
/// A client trusting `roots` (self-signed leaves) and offering `alpn`.
fn connector(roots: &[&Cert], alpn: &[&[u8]]) -> BoxResult<TlsConnector> {
    let mut store = RootCertStore::empty();
    for cert in roots {
        store.add(CertificateDer::from(cert.der.clone()))?;
    }
    let mut config =
        ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(store)
            .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    Ok(TlsConnector::from(Arc::new(config)))
}

async fn connect(
    connector: &TlsConnector,
    addr: SocketAddr,
    host: &str,
) -> BoxResult<TlsStream<TcpStream>> {
    let tcp = TcpStream::connect(addr).await?;
    let name = ServerName::try_from(host.to_owned())?;
    Ok(tokio::time::timeout(WAIT, connector.connect(name, tcp)).await??)
}

fn served_cert(tls: &TlsStream<TcpStream>) -> Option<Vec<u8>> {
    let certs = tls.get_ref().1.peer_certificates()?;
    certs.first().map(|c| c.as_ref().to_vec())
}

fn alpn(tls: &TlsStream<TcpStream>) -> Option<Vec<u8>> {
    tls.get_ref().1.alpn_protocol().map(<[u8]>::to_vec)
}

type H2 = http2::SendRequest<Empty<Bytes>>;

async fn h2(tls: TlsStream<TcpStream>) -> BoxResult<H2> {
    let (send, conn) = http2::handshake(TokioExecutor::new(), TokioIo::new(tls)).await?;
    tokio::spawn(conn);
    Ok(send)
}

async fn get_h2(send: &mut H2, host: &str, path: &str) -> BoxResult<(StatusCode, String)> {
    let req = Request::get(format!("https://{host}{path}")).body(Empty::new())?;
    let response = tokio::time::timeout(WAIT, send.send_request(req)).await??;
    let status = response.status();
    let body = response.into_body().collect().await?.to_bytes();
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

#[tokio::test]
async fn two_hostnames_two_certificates_on_one_port_with_h2() -> TestResult {
    let (a, b) = (Site::new("a", &["a.test"])?, Site::new("b", &["b.test"])?);
    let edge = edge(&a, &b).await?;
    let client = connector(&[&a.cert, &b.cert], &[b"h2", b"http/1.1"])?;
    for (host, site, app) in [("a.test", &a, "app-a"), ("b.test", &b, "app-b")] {
        let tls = connect(&client, edge.addr, host).await?;
        assert_eq!(served_cert(&tls).as_deref(), Some(site.cert.der.as_slice()));
        assert_eq!(alpn(&tls).as_deref(), Some(&b"h2"[..]));
        let mut send = h2(tls).await?;
        let (status, body) = get_h2(&mut send, host, "/").await?;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body, format!("{app} proto=https path=/"));
    }
    // A name the table lacks gets no certificate: the handshake fails.
    let other = connector(&[&a.cert], &[b"h2"])?;
    assert!(connect(&other, edge.addr, "c.test").await.is_err());
    Ok(())
}

#[tokio::test]
async fn http1_client_negotiates_http1_and_plain_listener_keeps_http() -> TestResult {
    let (a, b) = (Site::new("a", &["a.test"])?, Site::new("b", &["b.test"])?);
    let edge = edge(&a, &b).await?;
    let tls = connect(&connector(&[&a.cert], &[b"http/1.1"])?, edge.addr, "a.test").await?;
    assert_eq!(alpn(&tls).as_deref(), Some(&b"http/1.1"[..]));
    let (mut send, conn) = http1::handshake(TokioIo::new(tls)).await?;
    tokio::spawn(conn);
    let req = Request::get("/x")
        .header("host", "a.test")
        .body(Empty::<Bytes>::new())?;
    let body = send
        .send_request(req)
        .await?
        .into_body()
        .collect()
        .await?
        .to_bytes();
    assert_eq!(&body[..], b"app-a proto=https path=/x");

    // The same proxy on a plain port still says http.
    let plain = TcpListener::bind("127.0.0.1:0").await?;
    let plain_addr = plain.local_addr()?;
    tokio::spawn(blok_router::serve(plain, edge.proxy.clone()));
    let (mut send, conn) =
        http1::handshake(TokioIo::new(TcpStream::connect(plain_addr).await?)).await?;
    tokio::spawn(conn);
    let req = Request::get("/")
        .header("host", "a.test")
        .body(Empty::<Bytes>::new())?;
    let body = send
        .send_request(req)
        .await?
        .into_body()
        .collect()
        .await?
        .to_bytes();
    assert_eq!(&body[..], b"app-a proto=http path=/");
    Ok(())
}

#[tokio::test]
async fn swapping_the_table_keeps_open_connections() -> TestResult {
    let (a, b) = (Site::new("a", &["a.test"])?, Site::new("b", &["b.test"])?);
    let a2 = Site::new("a2", &["a.test"])?;
    let edge = edge(&a, &b).await?;
    let client = connector(&[&a.cert, &a2.cert, &b.cert], &[b"h2"])?;

    let open = connect(&client, edge.addr, "a.test").await?;
    assert_eq!(served_cert(&open).as_deref(), Some(a.cert.der.as_slice()));
    let mut open = h2(open).await?;
    assert_eq!(get_h2(&mut open, "a.test", "/1").await?.0, StatusCode::OK);

    let old = edge.certs.replace(CertTable::from_entries(&[
        a2.entry(&["a.test"]),
        b.entry(&["b.test"]),
    ])?);
    assert_eq!(old.hosts().count(), 2);

    // The open connection keeps working on the certificate it agreed on.
    let (status, body) = get_h2(&mut open, "a.test", "/2").await?;
    assert_eq!(
        (status, body.as_str()),
        (StatusCode::OK, "app-a proto=https path=/2")
    );
    // A new connection gets the new certificate. (A new client: one that resumes its earlier
    // TLS session skips the certificate, as with any server.)
    let client = connector(&[&a.cert, &a2.cert, &b.cert], &[b"h2"])?;
    let fresh = connect(&client, edge.addr, "a.test").await?;
    assert_eq!(served_cert(&fresh).as_deref(), Some(a2.cert.der.as_slice()));
    let mut fresh = h2(fresh).await?;
    assert_eq!(get_h2(&mut fresh, "a.test", "/3").await?.0, StatusCode::OK);
    Ok(())
}

#[tokio::test]
async fn a_bad_certificate_is_refused_and_the_old_table_stays() -> TestResult {
    let (a, b) = (Site::new("a", &["a.test"])?, Site::new("b", &["b.test"])?);
    let edge = edge(&a, &b).await?;
    let bad = CertEntry {
        hosts: vec!["a.test".to_owned()],
        chain_pem: b"-----BEGIN CERTIFICATE-----\nnot base64!\n-----END CERTIFICATE-----\n"
            .to_vec(),
        key_pem: a.key.pem(),
    };
    let refused = CertTable::from_entries(&[bad, b.entry(&["b.test"])]);
    assert!(matches!(refused, Err(CertError::BadPem(_))), "{refused:?}");
    // Nothing was swapped: a.test still gets its certificate.
    let tls = connect(&connector(&[&a.cert], &[b"h2"])?, edge.addr, "a.test").await?;
    assert_eq!(served_cert(&tls).as_deref(), Some(a.cert.der.as_slice()));
    assert_eq!(edge.certs.table().hosts().count(), 2);
    Ok(())
}

fn refused(entry: &CertEntry) -> Option<CertError> {
    CertTable::new().with_cert(entry).err()
}

#[test]
fn certificates_are_checked_before_they_enter_the_table() -> TestResult {
    let (a, b) = (Site::new("a", &["a.test"])?, Site::new("b", &["b.test"])?);
    let empty_chain = CertEntry {
        chain_pem: Vec::new(),
        ..a.entry(&["a.test"])
    };
    assert!(matches!(refused(&empty_chain), Some(CertError::BadPem(_))));
    let no_key = CertEntry {
        key_pem: b"nothing".to_vec(),
        ..a.entry(&["a.test"])
    };
    assert!(matches!(refused(&no_key), Some(CertError::BadPem(_))));
    let mismatch = CertEntry {
        key_pem: b.key.pem(),
        ..a.entry(&["a.test"])
    };
    assert_eq!(refused(&mismatch), Some(CertError::KeyMismatch));
    assert_eq!(
        refused(&a.entry(&["b.test"])),
        Some(CertError::NameNotCovered("b.test".to_owned()))
    );
    assert_eq!(refused(&a.entry(&[])), Some(CertError::NoHosts));
    let twice = CertTable::from_entries(&[a.entry(&["a.test"]), a.entry(&["A.test."])]);
    assert_eq!(
        twice.err(),
        Some(CertError::DuplicateHost("a.test".to_owned()))
    );
    Ok(())
}

fn site_with(spec: &Spec<'_>) -> BoxResult<Site> {
    let key = Key::generate().map_err(|_| "key generation failed")?;
    let cert = self_signed(spec, &key);
    Ok(Site { key, cert })
}

#[test]
fn expired_future_and_client_only_certificates_are_refused() -> TestResult {
    let expired = site_with(&Spec {
        validity: ("20200101000000Z", "20210101000000Z"),
        ..Spec::leaf("old", &["a.test"])
    })?;
    assert_eq!(
        refused(&expired.entry(&["a.test"])),
        Some(CertError::Expired)
    );
    let future = site_with(&Spec {
        validity: ("20900101000000Z", "20991231235959Z"),
        ..Spec::leaf("new", &["a.test"])
    })?;
    assert_eq!(
        refused(&future.entry(&["a.test"])),
        Some(CertError::NotYetValid)
    );
    let client_only = site_with(&Spec {
        server_auth: false,
        ..Spec::leaf("client", &["a.test"])
    })?;
    assert_eq!(
        refused(&client_only.entry(&["a.test"])),
        Some(CertError::NotForServerAuth)
    );
    Ok(())
}

#[test]
fn a_chain_must_reach_the_issuer_and_wildcards_cover_one_label() -> TestResult {
    let ca_key = Key::generate().map_err(|_| "key generation failed")?;
    let ca = self_signed(
        &Spec {
            ca: true,
            ..Spec::leaf("Test CA", &[])
        },
        &ca_key,
    );
    let key = Key::generate().map_err(|_| "key generation failed")?;
    let leaf = signed(&Spec::leaf("w", &["*.w.test"]), &key, "Test CA", &ca_key);
    let lone = CertEntry {
        hosts: vec!["*.w.test".to_owned()],
        chain_pem: leaf.pem(),
        key_pem: key.pem(),
    };
    assert_eq!(refused(&lone), Some(CertError::IncompleteChain));
    let full = CertEntry {
        chain_pem: [leaf.pem(), ca.pem()].concat(),
        ..lone.clone()
    };
    let table = CertTable::new().with_cert(&full)?;
    let served = |host| {
        table
            .lookup(Some(host))
            .map(|k| k.cert[0].as_ref().to_vec())
    };
    assert_eq!(served("x.w.test"), Some(leaf.der.clone()));
    assert_eq!(served("X.W.TEST"), Some(leaf.der.clone()));
    assert_eq!(served("a.b.w.test"), None);
    assert_eq!(served("w.test"), None);
    // A wildcard host needs a wildcard name.
    let exact = site_with(&Spec::leaf("e", &["x.w.test"]))?;
    assert_eq!(
        refused(&exact.entry(&["*.w.test"])),
        Some(CertError::NameNotCovered("*.w.test".to_owned()))
    );
    Ok(())
}

#[test]
fn the_fallback_answers_clients_without_a_known_name() -> TestResult {
    let (a, b) = (Site::new("a", &["a.test"])?, Site::new("b", &["b.test"])?);
    let table = CertTable::new()
        .with_cert(&a.entry(&["a.test"]))?
        .with_fallback(&b.entry(&["b.test"]))?;
    let served = |host| table.lookup(host).map(|k| k.cert[0].as_ref().to_vec());
    assert_eq!(served(Some("a.test")), Some(a.cert.der.clone()));
    assert_eq!(served(Some("z.test")), Some(b.cert.der.clone()));
    assert_eq!(served(None), Some(b.cert.der.clone()));
    Ok(())
}

#[cfg(unix)]
#[test]
fn key_files_must_be_private() -> TestResult {
    use std::os::unix::fs::PermissionsExt;
    let a = Site::new("a", &["a.test"])?;
    let dir = std::env::temp_dir().join(format!("blok-router-tls-{}", std::process::id()));
    std::fs::create_dir_all(&dir)?;
    let (chain, key) = (dir.join("fullchain.pem"), dir.join("key.pem"));
    std::fs::write(&chain, a.cert.pem())?;
    std::fs::write(&key, a.key.pem())?;
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644))?;
    let hosts = vec!["a.test".to_owned()];
    let open = CertEntry::from_files(hosts.clone(), &chain, &key);
    assert!(
        matches!(open, Err(CertError::KeyFileOpen(_, 0o644))),
        "{open:?}"
    );
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
    let entry = CertEntry::from_files(hosts, &chain, &key)?;
    CertTable::new().with_cert(&entry)?;
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn the_plain_port_redirects_to_https_except_acme_challenges() -> TestResult {
    let (a, b) = (Site::new("a", &["a.test"])?, Site::new("b", &["b.test"])?);
    let edge = edge(&a, &b).await?;
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(serve_redirect(listener, edge.proxy.clone(), 8443));
    let (mut send, conn) = http1::handshake(TokioIo::new(TcpStream::connect(addr).await?)).await?;
    tokio::spawn(conn);
    let req = Request::get("/orders?page=2")
        .header("host", "A.test:80")
        .body(Empty::<Bytes>::new())?;
    let response = send.send_request(req).await?;
    assert_eq!(response.status(), StatusCode::PERMANENT_REDIRECT);
    assert_eq!(
        response.headers()["location"],
        "https://a.test:8443/orders?page=2"
    );
    let req = Request::get("/.well-known/acme-challenge/tok")
        .header("host", "a.test")
        .body(Empty::<Bytes>::new())?;
    let body = send
        .send_request(req)
        .await?
        .into_body()
        .collect()
        .await?
        .to_bytes();
    assert_eq!(
        &body[..],
        b"app-a proto=http path=/.well-known/acme-challenge/tok"
    );
    Ok(())
}

#[tokio::test]
async fn the_plain_port_proxies_a_route_that_does_not_redirect() -> TestResult {
    let (a, b) = (Site::new("a", &["a.test"])?, Site::new("b", &["b.test"])?);
    let edge = edge(&a, &b).await?;
    let app = edge.proxy.routes().lookup("a.test").ok_or("a route")?;
    let options = RouteOptions {
        redirect_http: false,
        ..RouteOptions::default()
    };
    edge.proxy.replace_routes(
        RouteTable::new().with_route("a.test", Route::new(app.upstreams().to_vec(), options)?)?,
    );
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(serve_redirect(listener, edge.proxy.clone(), 443));
    let (mut send, conn) = http1::handshake(TokioIo::new(TcpStream::connect(addr).await?)).await?;
    tokio::spawn(conn);
    for (host, status) in [
        ("a.test", StatusCode::OK),
        ("nobody.test", StatusCode::PERMANENT_REDIRECT),
    ] {
        let req = Request::get("/")
            .header("host", host)
            .body(Empty::<Bytes>::new())?;
        let response = send.send_request(req).await?;
        assert_eq!(response.status(), status, "{host}");
        response.into_body().collect().await?;
    }
    Ok(())
}
