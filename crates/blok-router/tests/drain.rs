//! Upgrades without downtime (CLOUD-49): a second edge binds the same port with `SO_REUSEPORT`,
//! the first stops accepting and drains, and clients under constant load see no failure.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use blok_router::{
    Proxy, ProxyConfig, Route, RouteOptions, RouteTable, Upstream, bind_reuseport, serve_draining,
};
use bytes::Bytes;
use http::header::CONNECTION;
use http::{Request, Response, StatusCode};
use http_body_util::{BodyExt, Empty, Full};
use hyper::body::Incoming;
use hyper::client::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;
type BoxResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

/// An app that answers `ok` after `delay` (so requests are in flight when a drain starts).
async fn spawn_app(delay: Duration) -> std::io::Result<SocketAddr> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let service = service_fn(move |_req: Request<Incoming>| async move {
                    tokio::time::sleep(delay).await;
                    Ok::<_, Infallible>(Response::new(Full::new(Bytes::from_static(b"ok"))))
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(stream), service)
                    .await;
            });
        }
    });
    Ok(addr)
}

fn proxy_to(app: SocketAddr) -> BoxResult<Proxy> {
    let route = Route::new(
        vec![Upstream::parse(&app.to_string())?],
        RouteOptions::default(),
    )?;
    Ok(Proxy::new(
        RouteTable::new().with_fallback(route),
        ProxyConfig::default(),
    ))
}

/// One edge on `addr` (shared with `SO_REUSEPORT`), draining for up to `drain` once the
/// returned sender fires.
fn start_edge(
    addr: SocketAddr,
    proxy: Proxy,
    drain: Duration,
) -> BoxResult<(SocketAddr, oneshot::Sender<()>, tokio::task::JoinHandle<()>)> {
    let listener = bind_reuseport(addr)?;
    let bound = listener.local_addr()?;
    let (tx, rx) = oneshot::channel::<()>();
    let task = tokio::spawn(serve_draining(
        listener,
        proxy,
        async {
            let _ = rx.await;
        },
        drain,
    ));
    Ok((bound, tx, task))
}

async fn connect(addr: SocketAddr) -> BoxResult<http1::SendRequest<Empty<Bytes>>> {
    let stream = TcpStream::connect(addr).await?;
    let (send, conn) = http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(conn);
    Ok(send)
}

/// Sends one GET on `send`; true when the connection may be used again.
async fn get(send: &mut http1::SendRequest<Empty<Bytes>>) -> BoxResult<bool> {
    send.ready().await?;
    let req = Request::get("/")
        .header("host", "app.test")
        .body(Empty::new())?;
    let response = send.send_request(req).await?;
    let reusable = response
        .headers()
        .get(CONNECTION)
        .is_none_or(|v| !v.as_bytes().eq_ignore_ascii_case(b"close"));
    let status = response.status();
    let body = response.into_body().collect().await?.to_bytes();
    if status != StatusCode::OK || body.as_ref() != b"ok" {
        return Err(format!("unexpected answer {status} {body:?}").into());
    }
    Ok(reusable)
}

#[derive(Default)]
struct Tally {
    ok: AtomicU64,
    failed: AtomicU64,
}

/// A client sending requests one after another until `stop`: on a new connection each time,
/// or on one kept alive (a new one once the server says `Connection: close`).
async fn client(addr: SocketAddr, keep_alive: bool, stop: Arc<AtomicBool>, tally: Arc<Tally>) {
    let mut open: Option<http1::SendRequest<Empty<Bytes>>> = None;
    while !stop.load(Ordering::SeqCst) {
        let sent = async {
            let mut send = match open.take() {
                Some(send) if !send.is_closed() => send,
                _ => connect(addr).await?,
            };
            if get(&mut send).await? && keep_alive {
                open = Some(send);
            }
            BoxResult::Ok(())
        };
        match sent.await {
            Ok(()) => tally.ok.fetch_add(1, Ordering::SeqCst),
            Err(err) => {
                eprintln!("request failed (keep_alive={keep_alive}): {err:?}");
                tally.failed.fetch_add(1, Ordering::SeqCst)
            }
        };
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_second_edge_takes_over_while_the_first_drains_with_no_failed_request() -> TestResult {
    let app = spawn_app(Duration::from_millis(3)).await?;
    let any_port: SocketAddr = "127.0.0.1:0".parse()?;
    let (addr, stop_old, old) = start_edge(any_port, proxy_to(app)?, Duration::from_secs(10))?;
    let stop = Arc::new(AtomicBool::new(false));
    let tally = Arc::new(Tally::default());
    let clients: Vec<_> = (0..16)
        .map(|i| tokio::spawn(client(addr, i % 2 == 0, stop.clone(), tally.clone())))
        .collect();
    tokio::time::sleep(Duration::from_millis(400)).await;
    let (_, stop_new, new) = start_edge(addr, proxy_to(app)?, Duration::from_secs(10))?;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let before = tally.ok.load(Ordering::SeqCst);
    let _ = stop_old.send(());
    tokio::time::timeout(Duration::from_secs(10), old).await??;
    tokio::time::sleep(Duration::from_millis(400)).await;
    stop.store(true, Ordering::SeqCst);
    for c in clients {
        c.await?;
    }
    let (ok, failed) = (
        tally.ok.load(Ordering::SeqCst),
        tally.failed.load(Ordering::SeqCst),
    );
    eprintln!("requests: {ok} ok, {failed} failed ({before} before the old edge stopped)");
    assert_eq!(failed, 0, "no request may fail across the upgrade");
    assert!(
        ok > before + 100,
        "the new edge kept serving: {ok} vs {before}"
    );
    let _ = stop_new.send(());
    tokio::time::timeout(Duration::from_secs(10), new).await??;
    Ok(())
}

#[tokio::test]
async fn a_request_in_flight_finishes_and_the_drain_timeout_cuts_the_rest() -> TestResult {
    let slow = spawn_app(Duration::from_millis(400)).await?;
    let any_port: SocketAddr = "127.0.0.1:0".parse()?;
    let (addr, stop, task) = start_edge(any_port, proxy_to(slow)?, Duration::from_secs(5))?;
    let mut send = connect(addr).await?;
    let in_flight = tokio::spawn(async move { get(&mut send).await.map_err(|e| e.to_string()) });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = stop.send(());
    // The request in flight completes, told to close its connection.
    assert_eq!(in_flight.await?, Ok(false));
    tokio::time::timeout(Duration::from_secs(2), task).await??;
    // The listener is closed: nothing answers on the port any more.
    assert!(TcpStream::connect(addr).await.is_err());

    let stuck = spawn_app(Duration::from_secs(30)).await?;
    let (addr, stop, task) = start_edge(any_port, proxy_to(stuck)?, Duration::from_millis(300))?;
    let mut send = connect(addr).await?;
    let hung = tokio::spawn(async move { get(&mut send).await.map_err(|e| e.to_string()) });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let _ = stop.send(());
    let started = std::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(2), task).await??;
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(
        hung.await?.is_err(),
        "past the drain timeout the request is cut"
    );
    Ok(())
}
