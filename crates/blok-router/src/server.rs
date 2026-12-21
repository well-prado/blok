//! Accepting client connections: HTTP/1.1 (with upgrades) and HTTP/2 (h2c) on one port.

use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;

use hyper::service::service_fn;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder;
use tokio::net::{TcpListener, TcpStream};

use crate::proxy::Proxy;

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
    if let Err(err) = stream.set_nodelay(true) {
        tracing::debug!(error = %err, "set_nodelay failed");
    }
    tokio::spawn(async move {
        let service = service_fn(move |req| {
            let proxy = proxy.clone();
            async move { Ok::<_, Infallible>(proxy.handle(req, peer).await) }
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
    });
}
