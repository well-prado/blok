//! Accepting client connections: HTTP/1.1 (with upgrades) and HTTP/2 (h2c) on one port, the
//! same over TLS with ALPN (P1-3), and the plain port that redirects to it.
//!
//! Every listener stops the same way: once its shutdown future completes it stops accepting.
//! The `*_draining` variants (CLOUD-49) then take the connections already queued in the kernel's
//! backlog, close the listener, and ask every open connection to finish: a request in flight
//! completes (HTTP/1.1 answers it with `Connection: close`, HTTP/2 sends `GOAWAY`), an idle
//! connection gets [`IDLE_GRACE`] for a request already on its way, and whatever is still open
//! after the drain timeout is cut. Without draining, open connections finish on their own tasks.

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use http::header::{HOST, HeaderValue, LOCATION};
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Empty};
use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, watch};
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;

use crate::acme::{ACME_CHALLENGE_PATH, ACME_TLS_ALPN};
use crate::error::CertError;
use crate::proxy::{BoxError, Proxy, ProxyBody, Scheme};
use crate::table::normalize_host;
use crate::tls::TlsCerts;

/// Longest wait for a client to finish its TLS handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// While draining, how long an idle connection is kept for a request the client may already
/// have sent: closing it at once would lose that request.
pub const IDLE_GRACE: Duration = Duration::from_millis(500);

/// Serves `proxy` on `listener` until the task is dropped.
pub async fn serve(listener: TcpListener, proxy: Proxy) {
    serve_until(listener, proxy, std::future::pending()).await;
}

/// Serves `proxy` on `listener` until `shutdown` completes; then stops accepting (open
/// connections finish on their own tasks).
pub async fn serve_until(listener: TcpListener, proxy: Proxy, shutdown: impl Future<Output = ()>) {
    accept_loop(listener, shutdown, None, plain_handler(proxy)).await;
}

/// [`serve_until`], then drains: queued connections are taken, every open connection finishes
/// its request in flight, and the call returns once all are closed or `drain` has passed.
pub async fn serve_draining(
    listener: TcpListener,
    proxy: Proxy,
    shutdown: impl Future<Output = ()>,
    drain: Duration,
) {
    accept_loop(listener, shutdown, Some(drain), plain_handler(proxy)).await;
}

/// Answers every request on `listener` with `respond` until `shutdown`, then drains.
pub(crate) async fn serve_with<R, Fut>(
    listener: TcpListener,
    shutdown: impl Future<Output = ()>,
    drain: Duration,
    respond: R,
) where
    R: Fn(Request<hyper::body::Incoming>, SocketAddr) -> Fut + Clone + Send + Sync + 'static,
    Fut: Future<Output = Response<ProxyBody>> + Send + 'static,
{
    let on_conn = move |stream, peer, stop| -> Conn {
        let respond = respond.clone();
        Box::pin(drive(stream, peer, move |req| respond(req, peer), stop))
    };
    accept_loop(listener, shutdown, Some(drain), on_conn).await;
}

fn plain_handler(proxy: Proxy) -> impl FnMut(TcpStream, SocketAddr, Stop) -> Conn {
    move |stream, peer, stop| Box::pin(serve_http(stream, peer, proxy.clone(), Scheme::Plain, stop))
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
    accept_loop(listener, shutdown, None, tls_handler(acceptor, proxy)).await;
    Ok(())
}

/// [`serve_tls_until`], then drains as [`serve_draining`] does.
pub async fn serve_tls_draining(
    listener: TcpListener,
    proxy: Proxy,
    certs: TlsCerts,
    shutdown: impl Future<Output = ()>,
    drain: Duration,
) -> Result<(), CertError> {
    let acceptor = TlsAcceptor::from(certs.server_config()?);
    accept_loop(
        listener,
        shutdown,
        Some(drain),
        tls_handler(acceptor, proxy),
    )
    .await;
    Ok(())
}

fn tls_handler(
    acceptor: TlsAcceptor,
    proxy: Proxy,
) -> impl FnMut(TcpStream, SocketAddr, Stop) -> Conn {
    move |stream, peer, stop| {
        Box::pin(handshake(
            acceptor.clone(),
            stream,
            peer,
            proxy.clone(),
            stop,
        ))
    }
}

async fn handshake(
    acceptor: TlsAcceptor,
    stream: TcpStream,
    peer: SocketAddr,
    proxy: Proxy,
    stop: Stop,
) {
    match tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(stream)).await {
        Ok(Ok(tls)) => serve_accepted(tls, peer, proxy, stop).await,
        Ok(Err(err)) => tracing::debug!(%peer, error = %err, "TLS handshake failed"),
        Err(_) => tracing::debug!(%peer, "TLS handshake timed out"),
    }
}

async fn serve_accepted(
    tls: tokio_rustls::server::TlsStream<TcpStream>,
    peer: SocketAddr,
    proxy: Proxy,
    stop: Stop,
) {
    // A TLS-ALPN-01 validator only checks the certificate, then closes (RFC 8737).
    if tls.get_ref().1.alpn_protocol() == Some(ACME_TLS_ALPN) {
        tracing::debug!(%peer, "answered a TLS-ALPN-01 challenge");
        return;
    }
    serve_http(tls, peer, proxy, Scheme::Tls, stop).await;
}

/// Serves the plain port next to [`serve_tls`]: every request is sent to the same host and path
/// over `https` with `308`, except ACME HTTP-01 challenges (`/.well-known/acme-challenge/`),
/// which go through `proxy` unchanged, as do routes with [`crate::RouteOptions::redirect_http`]
/// off. `https_port` is left out of the target when it is 443.
pub async fn serve_redirect(listener: TcpListener, proxy: Proxy, https_port: u16) {
    let handler = redirect_handler(proxy, https_port);
    accept_loop(listener, std::future::pending(), None, handler).await;
}

/// [`serve_redirect`] until `shutdown` completes, then drains as [`serve_draining`] does.
pub async fn serve_redirect_draining(
    listener: TcpListener,
    proxy: Proxy,
    https_port: u16,
    shutdown: impl Future<Output = ()>,
    drain: Duration,
) {
    let handler = redirect_handler(proxy, https_port);
    accept_loop(listener, shutdown, Some(drain), handler).await;
}

fn redirect_handler(
    proxy: Proxy,
    https_port: u16,
) -> impl FnMut(TcpStream, SocketAddr, Stop) -> Conn {
    move |stream, peer, stop| {
        let proxy = proxy.clone();
        let respond = move |req: Request<hyper::body::Incoming>| {
            let proxy = proxy.clone();
            async move {
                match https_target(&req, https_port) {
                    Some((host, target)) if proxy.redirects(&host) => redirect(&target),
                    _ => proxy.handle(req, peer).await,
                }
            }
        };
        Box::pin(drive(stream, peer, respond, stop))
    }
}

/// The shutdown signal every connection of a listener watches: true once it drains.
type Stop = watch::Receiver<bool>;
type Conn = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Accepts until `shutdown`, spawning `on_conn` for each connection; then drains when `drain`
/// is set, else leaves the connections running.
async fn accept_loop<F>(
    listener: TcpListener,
    shutdown: impl Future<Output = ()>,
    drain: Option<Duration>,
    mut on_conn: F,
) where
    F: FnMut(TcpStream, SocketAddr, Stop) -> Conn,
{
    let (stop_tx, stop) = watch::channel(false);
    let mut conns = JoinSet::new();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            () = &mut shutdown => break,
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
            accepted = listener.accept() => {
                if let Some((stream, peer)) = accepted_or_wait(accepted).await {
                    conns.spawn(on_conn(stream, peer, stop.clone()));
                }
            }
        }
    }
    match drain {
        Some(drain) => {
            for (stream, peer) in take_backlog(listener) {
                conns.spawn(on_conn(stream, peer, stop.clone()));
            }
            let _ = stop_tx.send(true);
            drain_all(conns, drain).await;
        }
        None => conns.detach_all(),
    }
}

/// The accepted connection; after an error (out of file descriptors and the like), a short
/// wait instead of spinning.
async fn accepted_or_wait(
    accepted: std::io::Result<(TcpStream, SocketAddr)>,
) -> Option<(TcpStream, SocketAddr)> {
    match accepted {
        Ok((stream, peer)) => {
            set_nodelay(&stream);
            Some((stream, peer))
        }
        Err(err) => {
            tracing::warn!(error = %err, "accept failed");
            tokio::time::sleep(Duration::from_millis(50)).await;
            None
        }
    }
}

/// Waits for every connection to close, up to `drain`; then cuts the rest.
async fn drain_all(mut conns: JoinSet<()>, drain: Duration) {
    let open = conns.len();
    let all_closed = async { while conns.join_next().await.is_some() {} };
    if tokio::time::timeout(drain, all_closed).await.is_err() {
        tracing::warn!(
            open,
            left = conns.len(),
            "drain timed out; closing the rest"
        );
        conns.abort_all();
    }
}

/// The connections the kernel already queued for `listener`, which closing it would reset;
/// the listener is closed when this returns.
fn take_backlog(listener: TcpListener) -> Vec<(TcpStream, SocketAddr)> {
    let mut taken = Vec::new();
    let Ok(listener) = listener.into_std() else {
        return taken;
    };
    // `into_std` keeps the socket non-blocking: `accept` answers `WouldBlock` once it is empty.
    while let Ok((stream, peer)) = listener.accept() {
        let stream = stream.set_nonblocking(true).map(|()| stream);
        match stream.and_then(TcpStream::from_std) {
            Ok(stream) => {
                set_nodelay(&stream);
                taken.push((stream, peer));
            }
            Err(err) => tracing::debug!(%peer, error = %err, "queued connection lost"),
        }
    }
    taken
}

fn set_nodelay(stream: &TcpStream) {
    if let Err(err) = stream.set_nodelay(true) {
        tracing::debug!(error = %err, "set_nodelay failed");
    }
}

/// HTTP/1.1 (with upgrades) or HTTP/2 on one accepted connection, plain or after TLS.
async fn serve_http<S>(stream: S, peer: SocketAddr, proxy: Proxy, scheme: Scheme, stop: Stop)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let respond = move |req| {
        let proxy = proxy.clone();
        async move { proxy.handle_as(req, peer, scheme).await }
    };
    drive(stream, peer, respond, stop).await;
}

/// Requests a connection has started, so a drain can tell an idle connection from a busy one.
#[derive(Default)]
struct Activity {
    started: AtomicU64,
    finished: AtomicU64,
    arrived: Notify,
}

impl Activity {
    /// No request is in flight.
    fn idle(&self) -> bool {
        self.started.load(Ordering::SeqCst) == self.finished.load(Ordering::SeqCst)
    }

    /// Completes once a request starts after this call (a permit left by an earlier one does
    /// not count).
    async fn next_request(&self) {
        let seen = self.started.load(Ordering::SeqCst);
        while self.started.load(Ordering::SeqCst) == seen {
            self.arrived.notified().await;
        }
    }
}

/// `respond` as a hyper service that counts the requests it starts and finishes in `activity`.
fn counted<R, Fut>(
    activity: Arc<Activity>,
    respond: R,
) -> impl hyper::service::Service<
    Request<hyper::body::Incoming>,
    Response = Response<ProxyBody>,
    Error = Infallible,
    Future = impl Future<Output = Result<Response<ProxyBody>, Infallible>> + Send,
> + Clone
where
    R: Fn(Request<hyper::body::Incoming>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Response<ProxyBody>> + Send + 'static,
{
    let respond = Arc::new(respond);
    service_fn(move |req| {
        let (seen, respond) = (Arc::clone(&activity), Arc::clone(&respond));
        seen.started.fetch_add(1, Ordering::SeqCst);
        seen.arrived.notify_one();
        async move {
            let response = respond(req).await;
            seen.finished.fetch_add(1, Ordering::SeqCst);
            Ok::<_, Infallible>(response)
        }
    })
}

/// Completes when the connection should be asked to close: once its listener drains, at once
/// when a request is in flight (it finishes, told to close), else after the next request starts
/// or [`IDLE_GRACE`] passes, since a request may already be on the wire. Never, when the
/// listener stops without draining (its sender is dropped).
async fn time_to_close(mut stop: Stop, activity: Arc<Activity>) {
    if stop.wait_for(|stopping| *stopping).await.is_err() {
        return std::future::pending().await;
    }
    if activity.idle() {
        tokio::select! {
            () = activity.next_request() => {}
            () = tokio::time::sleep(IDLE_GRACE) => {}
        }
    }
}

/// Serves one connection with `respond`; once `stop` turns true, finishes it gracefully.
async fn drive<S, R, Fut>(stream: S, peer: SocketAddr, respond: R, stop: Stop)
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    R: Fn(Request<hyper::body::Incoming>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = Response<ProxyBody>> + Send + 'static,
{
    let activity = Arc::new(Activity::default());
    let service = counted(Arc::clone(&activity), respond);
    let mut builder = Builder::new(TokioExecutor::new());
    builder.http1().timer(TokioTimer::new());
    builder.http2().timer(TokioTimer::new());
    let conn = builder.serve_connection_with_upgrades(TokioIo::new(stream), service);
    tokio::pin!(conn);
    let close = time_to_close(stop, activity);
    tokio::pin!(close);
    let ended = tokio::select! {
        ended = conn.as_mut() => ended,
        () = &mut close => {
            conn.as_mut().graceful_shutdown();
            conn.await
        }
    };
    if let Err(err) = ended {
        tracing::debug!(%peer, error = %err, "connection ended with an error");
    }
}

/// The host `req` asks for and its `https` URL, or `None` for an ACME challenge (and a request with no host,
/// which the proxy answers 400).
fn https_target<B>(req: &Request<B>, https_port: u16) -> Option<(String, String)> {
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
    let target = match https_port {
        443 => format!("https://{host}{path}"),
        port => format!("https://{host}:{port}{path}"),
    };
    Some((host, target))
}

fn redirect(target: &str) -> Response<ProxyBody> {
    let mut response = Response::new(Empty::new().map_err(BoxError::from).boxed());
    *response.status_mut() = StatusCode::PERMANENT_REDIRECT;
    if let Ok(value) = HeaderValue::from_str(target) {
        response.headers_mut().insert(LOCATION, value);
    }
    response
}
