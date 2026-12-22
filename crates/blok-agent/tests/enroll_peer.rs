//! Enrollment against a mock control plane that signs the CSR with a test CA, then the peer API
//! over mTLS with the enrolled identity: a client certificate from the CA is accepted, none or one
//! from another CA is refused.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

mod common;

use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;

use axum::routing::post;
use axum::{Json, Router};
use blok_agent::identity::{DataDir, enroll_with};

/// A fixed key pair: the test host has no `wg`.
#[allow(clippy::unnecessary_wraps)] // the shape `enroll_with` takes
fn fake_wg() -> blok_agent::Result<(String, String)> {
    Ok((
        "YEh0dBfLiSmKmn0qaNo4sJDmEKXzkLp9g7KW71bCAWs=".to_owned(),
        "hSDwCYkwp1R0i33ctD73Wg2/Og0mOBr066SpjqqbTmo=".to_owned(),
    ))
}
use blok_agent::ledger::Ledger;
use blok_agent::peer::{PeerImages, PeerState, serve, server_config};
use blok_cloud_core::types::{
    EnrollReply, EnrollRequest, HostFacts, WireguardConfig, WireguardPeer,
};
use tokio::io::AsyncReadExt as _;

use rcgen::{
    BasicConstraints, CertificateParams, CertificateSigningRequestParams, ExtendedKeyUsagePurpose,
    IsCa, Issuer, KeyPair, SanType,
};

struct Ca {
    pem: String,
    issuer: Issuer<'static, KeyPair>,
}

fn new_ca(name: &str) -> Ca {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params
        .distinguished_name
        .push(rcgen::DnType::CommonName, name);
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let pem = params.self_signed(&key).unwrap().pem();
    Ca {
        pem,
        issuer: Issuer::new(params, key),
    }
}

/// A client certificate and key (PEM, concatenated) signed by `ca`.
fn client_identity(ca: &Ca) -> Vec<u8> {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(vec!["peer".to_owned()]).unwrap();
    params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ClientAuth];
    let cert = params.signed_by(&key, &ca.issuer).unwrap();
    format!("{}{}", cert.pem(), key.serialize_pem()).into_bytes()
}

fn facts() -> HostFacts {
    HostFacts {
        os: "test".into(),
        arch: "x86_64".into(),
        cpu: 2.0,
        mem_mb: 1024,
        disk_gb: 10,
        agent_version: "t".into(),
    }
}

async fn control_plane(ca: Arc<Ca>) -> String {
    let app = Router::new().route(
        "/agent/v1/enroll",
        post(move |Json(req): Json<EnrollRequest>| {
            let ca = ca.clone();
            async move {
                assert_eq!(req.token, "bke_once");
                assert_eq!(req.wg_public_key.len(), 44);
                let mut csr = CertificateSigningRequestParams::from_pem(&req.csr_pem).unwrap();
                csr.params.subject_alt_names = vec![SanType::IpAddress([127, 0, 0, 1].into())];
                csr.params.extended_key_usages = vec![
                    ExtendedKeyUsagePurpose::ServerAuth,
                    ExtendedKeyUsagePurpose::ClientAuth,
                ];
                let cert = csr.signed_by(&ca.issuer).unwrap();
                Json(EnrollReply {
                    host_id: "hst_1".into(),
                    agent_token: "bka_secret".into(),
                    cert_pem: cert.pem(),
                    ca_pem: ca.pem.clone(),
                    mesh_address: "10.90.0.1/32".into(),
                    control_url: String::new(),
                })
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{addr}")
}

fn mode(p: &std::path::Path) -> u32 {
    std::fs::metadata(p).unwrap().permissions().mode() & 0o777
}

#[tokio::test]
async fn enrolls_and_serves_peers_over_mtls() {
    let ca = Arc::new(new_ca("blok test ca"));
    let url = control_plane(ca.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let data = DataDir::new(tmp.path().join("agent"));
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    assert!(
        enroll_with(&data, &http, &url, "not-a-token", facts(), fake_wg)
            .await
            .is_err()
    );
    let id = enroll_with(&data, &http, &url, "bke_once", facts(), fake_wg)
        .await
        .unwrap();
    assert_eq!(id.host_id, "hst_1");
    assert_eq!(id.control_url, url);
    assert_eq!(data.load_token().unwrap(), "bka_secret");
    for secret in [data.token(), data.tls_key(), data.wg_private()] {
        assert_eq!(mode(&secret), 0o600, "{}", secret.display());
    }
    assert_eq!(mode(data.root()), 0o700);
    assert!(
        enroll_with(&data, &http, &url, "bke_once", facts(), fake_wg)
            .await
            .is_err(),
        "enrolls once"
    );

    let tls = server_config(
        &std::fs::read_to_string(data.tls_cert()).unwrap(),
        &std::fs::read_to_string(data.tls_key()).unwrap(),
        &std::fs::read_to_string(data.ca()).unwrap(),
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let digest = format!("sha256:{}", "c".repeat(64));
    let runtime = common::FakeRuntime::default();
    runtime.images.lock().unwrap().push(digest.clone());
    let runtime: Arc<dyn blok_agent::runtime::Runtime> = Arc::new(runtime);
    let state = PeerState {
        host_id: "hst_1".into(),
        runtime,
        generation: Arc::new(|| 42),
    };
    tokio::spawn(serve(listener, tls, state));

    let root = reqwest::Certificate::from_pem(ca.pem.as_bytes()).unwrap();
    let base = format!("https://127.0.0.1:{port}");
    let with = |identity: Option<Vec<u8>>| {
        let mut b = reqwest::Client::builder()
            .no_proxy()
            .use_rustls_tls()
            .add_root_certificate(root.clone());
        if let Some(pem) = identity {
            b = b.identity(reqwest::Identity::from_pem(&pem).unwrap());
        }
        b.build().unwrap()
    };
    let good = with(Some(client_identity(&ca)));
    let health: serde_json::Value = good
        .get(format!("{base}/v1/health"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        health,
        serde_json::json!({ "hostId": "hst_1", "generationApplied": 42 })
    );
    let bad_digest = good
        .get(format!("{base}/v1/images/latest"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_digest.status(), 400);

    assert!(
        with(None)
            .get(format!("{base}/v1/health"))
            .send()
            .await
            .is_err(),
        "no client cert"
    );
    let stranger = new_ca("another ca");
    let other = with(Some(client_identity(&stranger)));
    assert!(
        other.get(format!("{base}/v1/health")).send().await.is_err(),
        "foreign CA"
    );

    // Another host copies an image by digest: a peer that does not answer is skipped, and a digest
    // no peer has is `None` (the runtime then asks the registry).
    let ledger = Arc::new(Ledger::open(&data.ledger()).unwrap());
    let images = PeerImages::new(&data, ledger.clone(), port).unwrap();
    assert!(images.fetch(&digest).await.unwrap().is_none(), "no config");
    let peer = |ip: &str| WireguardPeer {
        host_id: "hst_2".into(),
        public_key: "k".into(),
        endpoint: "203.0.113.1:51820".into(),
        allowed_ips: vec![format!("{ip}/32")],
    };
    let mut cfg = common::config(1, vec![], &[]);
    cfg.wireguard = Some(WireguardConfig {
        address: "10.90.0.1/32".into(),
        listen_port: 51820,
        peers: vec![peer("127.0.0.2"), peer("127.0.0.1")],
    });
    ledger.store(&cfg).unwrap();
    let mut archive = String::new();
    let mut stream = images.fetch(&digest).await.unwrap().expect("a peer has it");
    stream.read_to_string(&mut archive).await.unwrap();
    assert_eq!(archive, format!("archive of {digest}"));
    let unknown = format!("sha256:{}", "d".repeat(64));
    assert!(images.fetch(&unknown).await.unwrap().is_none());
}
