//! Talking to the CA: an HTTPS client for `instant-acme` (rustls on `ring`, the Mozilla roots
//! plus any the config adds), the account (its key saved before it is first used) and one order
//! from new to certificate.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::Request;
use hyper_rustls::{HttpsConnector, HttpsConnectorBuilder};
use hyper_util::client::legacy::Client;
use hyper_util::client::legacy::connect::HttpConnector;
use hyper_util::rt::TokioExecutor;
use instant_acme::{
    Account, AuthorizationStatus, BodyWrapper, BytesResponse, ChallengeType, HttpClient,
    Identifier, Key, NewOrder, OrderStatus, RetryPolicy,
};
use rcgen::{CertificateParams, DistinguishedName, KeyPair};
use rustls::RootCertStore;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use crate::acme::challenge::{AlpnChallengeCert, ChallengeStore};
use crate::acme::store::{CertStore, StoredCert};
use crate::acme::{AcmeConfig, AcmeError, ChallengeKind};
use crate::tls::provider;

/// Longest wait for one request to the CA (connect, send, response head and body).
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

struct CaClient {
    client: Client<HttpsConnector<HttpConnector>, BodyWrapper<Bytes>>,
}

impl HttpClient for CaClient {
    fn request(
        &self,
        req: Request<BodyWrapper<Bytes>>,
    ) -> Pin<Box<dyn Future<Output = Result<BytesResponse, instant_acme::Error>> + Send>> {
        let sent = tokio::time::timeout(REQUEST_TIMEOUT, self.client.request(req));
        Box::pin(async move {
            match sent.await {
                Ok(Ok(response)) => Ok(BytesResponse::from(response)),
                Ok(Err(err)) => Err(instant_acme::Error::Other(Box::new(err))),
                Err(_) => Err(instant_acme::Error::Str("the CA did not answer in time")),
            }
        })
    }
}

fn ca_client(extra_roots_pem: Option<&[u8]>) -> Result<CaClient, AcmeError> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    if let Some(pem) = extra_roots_pem {
        for cert in CertificateDer::pem_slice_iter(pem) {
            let cert = cert.map_err(|err| AcmeError::Config(format!("CA roots: {err}")))?;
            roots
                .add(cert)
                .map_err(|err| AcmeError::Config(format!("CA roots: {err}")))?;
        }
    }
    let tls = rustls::ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()
        .map_err(|err| AcmeError::Config(err.to_string()))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let mut http = HttpConnector::new();
    http.enforce_http(false);
    http.set_connect_timeout(Some(Duration::from_secs(10)));
    let connector = HttpsConnectorBuilder::new()
        .with_tls_config(tls)
        .https_only()
        .enable_http1()
        .enable_http2()
        .wrap_connector(http);
    Ok(CaClient {
        client: Client::builder(TokioExecutor::new()).build(connector),
    })
}

#[allow(clippy::needless_pass_by_value)] // the shape `map_err` hands it
fn acme_error(err: instant_acme::Error) -> AcmeError {
    AcmeError::Acme(err.to_string())
}

/// The account at the configured CA: the stored key, or a new one saved durably first, then
/// registered (or found again: registering a known key returns its account).
pub(crate) async fn account(config: &AcmeConfig, store: &CertStore) -> Result<Account, AcmeError> {
    let pkcs8 = if let Some(pem) = store.load_account_key()? {
        PrivatePkcs8KeyDer::from_pem_slice(pem.as_bytes())
            .map_err(|err| AcmeError::Store(format!("account key: {err}")))?
    } else {
        let (_, pkcs8) = Key::generate_pkcs8().map_err(acme_error)?;
        let pem = KeyPair::try_from(&pkcs8)
            .map_err(|err| AcmeError::Crypto(err.to_string()))?
            .serialize_pem();
        store.save_account_key(&pem)?;
        pkcs8
    };
    let key = Key::from_pkcs8_der(pkcs8.clone_key()).map_err(acme_error)?;
    let http = ca_client(config.ca_roots_pem.as_deref())?;
    let (account, _) = Account::builder_with_http(Box::new(http))
        .create_from_key(
            (key, PrivateKeyDer::Pkcs8(pkcs8)),
            config.directory_url.clone(),
        )
        .await
        .map_err(acme_error)?;
    if let Some(email) = &config.contact_email {
        let contact = format!("mailto:{email}");
        account
            .update_contacts(&[contact.as_str()])
            .await
            .map_err(acme_error)?;
    }
    Ok(account)
}

/// A challenge published while an order is open, withdrawn when it ends either way.
enum Published {
    Http(String),
    Alpn(String),
}

/// Orders a certificate for `names`, answering its challenges through `challenges`.
pub(crate) async fn issue(
    account: &Account,
    names: &[String],
    kind: ChallengeKind,
    challenges: &Arc<dyn ChallengeStore>,
    timeout: Duration,
) -> Result<StoredCert, AcmeError> {
    let mut published = Vec::new();
    let result = order(account, names, kind, challenges, timeout, &mut published).await;
    for item in published {
        match item {
            Published::Http(token) => challenges.remove_http01(&token),
            Published::Alpn(host) => challenges.remove_tls_alpn01(&host),
        }
    }
    result
}

async fn order(
    account: &Account,
    names: &[String],
    kind: ChallengeKind,
    challenges: &Arc<dyn ChallengeStore>,
    timeout: Duration,
    published: &mut Vec<Published>,
) -> Result<StoredCert, AcmeError> {
    let identifiers: Vec<Identifier> = names.iter().cloned().map(Identifier::Dns).collect();
    let mut order = account
        .new_order(&NewOrder::new(&identifiers))
        .await
        .map_err(acme_error)?;
    let mut authorizations = order.authorizations();
    while let Some(authz) = authorizations.next().await {
        let mut authz = authz.map_err(acme_error)?;
        match authz.status {
            AuthorizationStatus::Pending => {}
            AuthorizationStatus::Valid => continue,
            other => return Err(AcmeError::Acme(format!("authorization is {other:?}"))),
        }
        let wanted = match kind {
            ChallengeKind::Http01 => ChallengeType::Http01,
            ChallengeKind::TlsAlpn01 => ChallengeType::TlsAlpn01,
        };
        let mut challenge = authz
            .challenge(wanted.clone())
            .ok_or_else(|| AcmeError::Acme(format!("the CA offers no {wanted:?} challenge")))?;
        let key_authorization = challenge.key_authorization();
        match kind {
            ChallengeKind::Http01 => {
                challenges.put_http01(&challenge.token, key_authorization.as_str())?;
                published.push(Published::Http(challenge.token.clone()));
            }
            ChallengeKind::TlsAlpn01 => {
                let host = challenge.identifier().to_string();
                let cert = AlpnChallengeCert::generate(&host, key_authorization.digest().as_ref())?;
                challenges.put_tls_alpn01(&host, &cert)?;
                published.push(Published::Alpn(host));
            }
        }
        challenge.set_ready().await.map_err(acme_error)?;
    }
    let retries = RetryPolicy::new().timeout(timeout);
    let status = order.poll_ready(&retries).await.map_err(acme_error)?;
    if status != OrderStatus::Ready {
        let detail = order.state().error.as_ref().map(ToString::to_string);
        return Err(AcmeError::Acme(format!(
            "order is {status:?}{}",
            detail.map(|d| format!(": {d}")).unwrap_or_default()
        )));
    }
    let (csr, key_pem) = csr(names)?;
    order.finalize_csr(&csr).await.map_err(acme_error)?;
    let chain_pem = order.poll_certificate(&retries).await.map_err(acme_error)?;
    Ok(StoredCert {
        names: names.to_vec(),
        chain_pem,
        key_pem,
    })
}

/// A fresh P-256 key and the DER CSR for `names` signed by it.
fn csr(names: &[String]) -> Result<(Vec<u8>, String), AcmeError> {
    let key = KeyPair::generate().map_err(|err| AcmeError::Crypto(err.to_string()))?;
    let mut params =
        CertificateParams::new(names.to_vec()).map_err(|err| AcmeError::Crypto(err.to_string()))?;
    params.distinguished_name = DistinguishedName::new();
    let csr = params
        .serialize_request(&key)
        .map_err(|err| AcmeError::Crypto(err.to_string()))?;
    Ok((csr.der().to_vec(), key.serialize_pem()))
}
