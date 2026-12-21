//! Accepting client connections: HTTP/1.1 (with upgrades) and HTTP/2 (h2c) on one port, the
//! same over TLS with ALPN (P1-3), and the plain port that redirects to it.

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;

use http::header::{HOST, HeaderValue, LOCATION};
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Empty};
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

use crate::acme::{ACME_CHALLENGE_PATH, ACME_TLS_ALPN};
use crate::error::CertError;
use crate::proxy::{BoxError, Proxy, ProxyBody, Scheme};
use crate::table::normalize_host;
use crate::tls::TlsCerts;

/// Longest wait for a client to finish its TLS handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Serves `proxy` on `listener` until the task is dropped.
pub async fn serve(listener: TcpListener, proxy: Proxy) {
    serve_until(listener, proxy, std::future::pending()).await;
}

/// Serves `proxy` on `listener` until `shutdown` completes; then stops accepting (open
/// connections finish on their own tasks).
pub async fn serve_until(listener: TcpListener, proxy: Proxy, shutdown: impl Future<Output = ()>) {
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => return,
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => spawn_connection(stream, peer, proxy.clone()),
                Err(err) => {
                    // Out of file descriptors and the like: wait a little instead of spinning.
                    tracing::warn!(error = %err, "accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            },
        }
    }
}

fn spawn_connection(stream: TcpStream, peer: SocketAddr, proxy: Proxy) {
    set_nodelay(&stream);
    tokio::spawn(serve_http(stream, peer, proxy, Scheme::Plain));
}

fn set_nodelay(stream: &TcpStream) {
    if let Err(err) = stream.set_nodelay(true) {
        tracing::debug!(error = %err, "set_nodelay failed");
    }
}

/// HTTP/1.1 (with upgrades) or HTTP/2 on one accepted connection, plain or after TLS.
async fn serve_http<S>(stream: S, peer: SocketAddr, proxy: Proxy, scheme: Scheme)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let service = service_fn(move |req| {
        let proxy = proxy.clone();
        async move { Ok::<_, Infallible>(proxy.handle_as(req, peer, scheme).await) }
    });
    let mut builder = Builder::new(TokioExecutor::new());
    builder.http1().timer(TokioTimer::new());
    builder.http2().timer(TokioTimer::new());
    if let Err(err) = builder
        .serve_connection_with_upgrades(TokioIo::new(stream), service)
        .await
    {
        tracing::debug!(%peer, error = %err, "connection ended with an error");
    }
}

/// Serves `proxy` over TLS on `listener` until the task is dropped. Every handshake picks its
/// certificate from `certs`' table at that moment ([`TlsCerts::replace`] swaps it); ALPN offers
/// `h2` and `http/1.1`, and requests go upstream with `X-Forwarded-Proto: https`.
pub async fn serve_tls(
    listener: TcpListener,
    proxy: Proxy,
    certs: TlsCerts,
) -> Result<(), CertError> {
    serve_tls_until(listener, proxy, certs, std::future::pending()).await
}

/// [`serve_tls`] until `shutdown` completes; open connections finish on their own tasks.
pub async fn serve_tls_until(
    listener: TcpListener,
    proxy: Proxy,
    certs: TlsCerts,
    shutdown: impl Future<Output = ()>,
) -> Result<(), CertError> {
    let acceptor = TlsAcceptor::from(certs.server_config()?);
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => return Ok(()),
            accepted = listener.accept() => match accepted {
                Ok((stream, peer)) => {
                    set_nodelay(&stream);
                    tokio::spawn(handshake(acceptor.clone(), stream, peer, proxy.clone()));
                }
                Err(err) => {
                    tracing::warn!(error = %err, "accept failed");
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            },
        }
    }
}

async fn handshake(acceptor: TlsAcceptor, stream: TcpStream, peer: SocketAddr, proxy: Proxy) {
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
        // A TLS-ALPN-01 validator only checks the certificate, then closes (RFC 8737).
        Ok(Ok(tls)) if tls.get_ref().1.alpn_protocol() == Some(ACME_TLS_ALPN) => {
            tracing::debug!(%peer, "answered a TLS-ALPN-01 challenge");
        }
        Ok(Ok(tls)) => serve_http(tls, peer, proxy, Scheme::Tls).await,
        Ok(Err(err)) => tracing::debug!(%peer, error = %err, "TLS handshake failed"),
        Err(_) => tracing::debug!(%peer, "TLS handshake timed out"),
    }
}

/// Serves the plain port next to [`serve_tls`]: every request is sent to the same host and path
/// over `https` with `308`, except ACME HTTP-01 challenges (`/.well-known/acme-challenge/`),
/// which go through `proxy` unchanged. `https_port` is left out of the target when it is 443.
pub async fn serve_redirect(listener: TcpListener, proxy: Proxy, https_port: u16) {
    loop {
        match listener.accept().await {
            Ok((stream, peer)) => {
                set_nodelay(&stream);
                let proxy = proxy.clone();
                tokio::spawn(async move {
                    let service = service_fn(move |req| {
                        let proxy = proxy.clone();
                        async move {
                            let response = match https_target(&req, https_port) {
                                Some(target) => redirect(&target),
                                None => proxy.handle(req, peer).await,
                            };
                            Ok::<_, Infallible>(response)
                        }
                    });
                    let builder = Builder::new(TokioExecutor::new());
                    if let Err(err) = builder
                        .serve_connection(TokioIo::new(stream), service)
                        .await
                    {
                        tracing::debug!(%peer, error = %err, "connection ended with an error");
                    }
                });
            }
            Err(err) => {
                tracing::warn!(error = %err, "accept failed");
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
    }
}

/// The `https` URL for `req`, or `None` for an ACME challenge (and a request with no host,
/// which the proxy answers 400).
fn https_target<B>(req: &Request<B>, https_port: u16) -> Option<String> {
    let path = req.uri().path_and_query().map_or("/", |p| p.as_str());
    if path.starts_with(ACME_CHALLENGE_PATH) {
        return None;
    }
    let host = req
        .uri()
        .host()
        .map(str::to_owned)
        .or_else(|| req.headers().get(HOST)?.to_str().ok().map(str::to_owned))
        .and_then(|h| normalize_host(&h))?;
    Some(match https_port {
        443 => format!("https://{host}{path}"),
        port => format!("https://{host}:{port}{path}"),
    })
}

fn redirect(target: &str) -> Response<ProxyBody> {
    let mut response = Response::new(Empty::new().map_err(BoxError::from).boxed());
    *response.status_mut() = StatusCode::PERMANENT_REDIRECT;
    if let Ok(value) = HeaderValue::from_str(target) {
        response.headers_mut().insert(LOCATION, value);
    }
    response
}
