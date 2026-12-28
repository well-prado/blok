//! BLOK-380: `http/request@1` to a service whose certificate a company's own authority signed. The
//! refusal says it is the certificate, and `NODE_EXTRA_CA_CERTS` or `SSL_CERT_FILE` names the
//! authority, as they do for a Node.js or Bun handler.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use rustls::pki_types::PrivateKeyDer;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_rustls::TlsAcceptor;

/// An authority's PEM, and the port of an HTTPS server on `localhost` it signed for.
#[allow(deprecated)] // ring: the provider the workspace builds rustls with.
async fn private_service() -> (String, u16) {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_pem = ca.self_signed(&ca_key).unwrap().pem();
    let issuer = Issuer::new(ca, ca_key);

    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    let cert = leaf.signed_by(&key, &issuer).unwrap();
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.der().clone()],
            PrivateKeyDer::Pkcs8(key.serialize_der().into()),
        )
        .unwrap();

    let acceptor = TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let Ok(mut tls) = acceptor.accept(socket).await else {
                continue;
            };
            let mut asked = [0_u8; 4096];
            let _ = tls.read(&mut asked).await;
            let answer = "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 11\r\nconnection: close\r\n\r\n{\"ok\":true}";
            let _ = tls.write_all(answer.as_bytes()).await;
            let _ = tls.shutdown().await;
        }
    });
    (ca_pem, port)
}

/// What `blokctl run http/request@1` says of the service, with `authority` in the environment.
async fn ask(dir: &Path, port: u16, authority: Option<(&str, &Path)>) -> (bool, String) {
    let mut cmd = tokio::process::Command::from(Command::new(env!("CARGO_BIN_EXE_blokctl")));
    cmd.arg("--cwd").arg(dir).args(["run", "http/request@1"]);
    let input = format!("{{\"url\":\"https://localhost:{port}/\"}}");
    cmd.args(["--input", &input]);
    for name in ["NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE", "DATABASE_URL"] {
        cmd.env_remove(name);
    }
    cmd.env("NO_PROXY", "localhost");
    if let Some((name, file)) = authority {
        cmd.env(name, file);
    }
    let out = cmd.output().await.unwrap();
    let said = String::from_utf8_lossy(&[out.stdout, out.stderr].concat()).into_owned();
    (out.status.success(), said)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_companys_own_authority_is_trusted_once_named() {
    let dir = tempfile::tempdir().unwrap();
    let init = Command::new(env!("CARGO_BIN_EXE_blokctl"))
        .arg("--cwd")
        .arg(dir.path())
        .args(["init", ".", "--runtimes", "runtime.wasi"])
        .output()
        .unwrap();
    assert!(init.status.success(), "{init:?}");
    let (pem, port) = private_service().await;
    let file = dir.path().join("company-ca.pem");
    std::fs::write(&file, pem).unwrap();

    let (ok, said) = ask(dir.path(), port, None).await;
    assert!(!ok && said.contains("http_unreachable"), "{said}");
    assert!(
        said.contains("certificate is not trusted") && said.contains("NODE_EXTRA_CA_CERTS"),
        "{said}"
    );
    for name in ["NODE_EXTRA_CA_CERTS", "SSL_CERT_FILE"] {
        let (ok, said) = ask(dir.path(), port, Some((name, &file))).await;
        assert!(ok && said.contains("\"ok\": true"), "{name}: {said}");
    }
    let (ok, said) = ask(
        dir.path(),
        port,
        Some(("SSL_CERT_FILE", Path::new("/nowhere/ca.pem"))),
    )
    .await;
    assert!(
        !ok && said.contains("adds no certificate authority"),
        "{said}"
    );
}

/// CLOUD-627: one connection's authority is trusted by that connection alone.
#[tokio::test(flavor = "multi_thread")]
async fn an_authority_in_hand_is_trusted_by_the_client_it_is_given_to() {
    let (pem, port) = private_service().await;
    let url = format!("https://localhost:{port}/");
    let new = || reqwest::Client::builder().no_proxy();
    let bare = new().build().unwrap();
    assert!(bare.get(&url).send().await.is_err());
    let trusting = blok_server::with_authority(new(), &pem).unwrap();
    let trusting = trusting.build().unwrap();
    assert_eq!(trusting.get(&url).send().await.unwrap().status(), 200);
    assert!(bare.get(&url).send().await.is_err());
    assert!(blok_server::with_authority(new(), "not a certificate").is_none());
}
