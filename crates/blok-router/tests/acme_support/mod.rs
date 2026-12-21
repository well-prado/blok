//! Helpers shared by the ACME tests: a client that records the served certificate whatever it
//! is (challenge certificates carry a critical extension no verifier accepts), store paths.
#![allow(dead_code, clippy::unwrap_used)]

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use blok_router::acme::{CertStatus, StoredCert};
use bytes::Bytes;
use http::{Request, StatusCode};
use http_body_util::{BodyExt, Empty};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};
use tokio::net::TcpStream;
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

pub type BoxResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub const WAIT: Duration = Duration::from_secs(5);

/// Accepts any certificate: the tests compare the served leaf byte for byte instead.
#[derive(Debug)]
struct AnyCert(Arc<rustls::crypto::CryptoProvider>);

impl ServerCertVerifier for AnyCert {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    // Signatures are not checked either: webpki parses the certificate to check them, and a
    // challenge certificate's critical acmeIdentifier extension stops it.
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Ok(HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[allow(deprecated)] // ring: the provider the workspace builds rustls with.
pub async fn handshake(
    addr: SocketAddr,
    host: &str,
    alpn: &[&[u8]],
) -> BoxResult<TlsStream<TcpStream>> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCert(provider)))
        .with_no_client_auth();
    config.alpn_protocols = alpn.iter().map(|p| p.to_vec()).collect();
    let tcp = TcpStream::connect(addr).await?;
    let name = ServerName::try_from(host.to_owned())?;
    let connector = TlsConnector::from(Arc::new(config));
    Ok(tokio::time::timeout(WAIT, connector.connect(name, tcp)).await??)
}

pub fn served_leaf(tls: &TlsStream<TcpStream>) -> Option<Vec<u8>> {
    let certs = tls.get_ref().1.peer_certificates()?;
    certs.first().map(|c| c.as_ref().to_vec())
}

pub fn stored_leaf(cert: &StoredCert) -> Vec<u8> {
    CertificateDer::pem_slice_iter(cert.chain_pem.as_bytes())
        .next()
        .and_then(Result::ok)
        .map(|c| c.as_ref().to_vec())
        .unwrap_or_default()
}

/// A fresh, empty directory under the system's temporary directory.
pub fn temp_dir(name: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let dir = std::env::temp_dir().join(format!("blok-acme-{name}-{}-{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// An HTTP/1.1 client over an open TLS connection.
pub async fn http1_over(tls: TlsStream<TcpStream>) -> BoxResult<http1::SendRequest<Empty<Bytes>>> {
    let (send, conn) = http1::handshake(TokioIo::new(tls)).await?;
    tokio::spawn(conn);
    Ok(send)
}

pub async fn get(
    send: &mut http1::SendRequest<Empty<Bytes>>,
    host: &str,
    path: &str,
) -> BoxResult<(StatusCode, String)> {
    let req = Request::get(path).header("host", host).body(Empty::new())?;
    let response = send.send_request(req).await?;
    let status = response.status();
    let body = response.into_body().collect().await?.to_bytes();
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

/// Polls `status` until `done` holds for the first certificate, or fails after `limit`.
pub async fn wait_for(
    status: impl Fn() -> Vec<CertStatus>,
    limit: Duration,
    done: impl Fn(&CertStatus) -> bool,
) -> BoxResult<CertStatus> {
    let start = tokio::time::Instant::now();
    loop {
        let now = status();
        if let Some(first) = now.first()
            && done(first)
        {
            return Ok(first.clone());
        }
        if start.elapsed() > limit {
            return Err(format!("timed out; status: {now:?}").into());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
