//! Runs the S3 API, or a replica, until told to stop.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::http::{StatusCode, header};
use axum::response::IntoResponse as _;
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::StoreError;
use crate::maintenance::{Maintenance, Schedule};
use crate::s3::{self, Service};

/// Addresses and jobs of a running store.
#[derive(Debug, Clone)]
pub struct ServeOptions {
    pub listen: SocketAddr,
    /// Where `/-/metrics` and `/-/status` answer; keep it off the public network.
    pub admin: Option<SocketAddr>,
    pub schedule: Schedule,
    /// Where the scrub keeps how far it is.
    pub scrub_state: PathBuf,
}

async fn bind(addr: SocketAddr) -> Result<TcpListener, StoreError> {
    TcpListener::bind(addr)
        .await
        .map_err(|e| StoreError::Replica(format!("cannot listen on {addr}: {e}")))
}

/// Waits until `stop` says so, or its sender is gone.
async fn stopped(mut stop: watch::Receiver<bool>) {
    let _ = stop.wait_for(|stop| *stop).await;
}

/// Serves `router` until `stop`, then lets the open requests end.
pub async fn serve_router(
    listen: SocketAddr,
    router: Router,
    stop: watch::Receiver<bool>,
) -> Result<(), StoreError> {
    let listener = bind(listen).await?;
    axum::serve(listener, router)
        .tcp_nodelay(true)
        .with_graceful_shutdown(stopped(stop))
        .await?;
    Ok(())
}

/// Serves the store and looks after it.
pub async fn serve(
    service: Arc<Service>,
    options: ServeOptions,
    stop: watch::Receiver<bool>,
) -> Result<(), StoreError> {
    service.cluster.refresh().await;
    let jobs = Maintenance {
        index: Arc::clone(&service.index),
        cluster: Arc::clone(&service.cluster),
    };
    let jobs = tokio::spawn(jobs.run(options.schedule, options.scrub_state));
    let admin = async {
        match options.admin {
            Some(addr) => serve_router(addr, admin_router(&service), stop.clone()).await,
            None => Ok(()),
        }
    };
    let api = serve_router(
        options.listen,
        s3::router(Arc::clone(&service)),
        stop.clone(),
    );
    let ended = tokio::try_join!(api, admin);
    jobs.abort();
    ended.map(drop)
}

fn admin_router(service: &Arc<Service>) -> Router {
    let (metrics, status) = (Arc::clone(service), Arc::clone(service));
    Router::new()
        .route(
            "/-/metrics",
            get(move || {
                let service = Arc::clone(&metrics);
                async move {
                    let mut out = service.cluster.metrics.render();
                    out.push_str(&replicas_up(&service));
                    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], out)
                }
            }),
        )
        .route(
            "/-/status",
            get(move || {
                let service = Arc::clone(&status);
                async move {
                    match status_json(&service).await {
                        Ok(status) => axum::Json(status).into_response(),
                        Err(e) => (StatusCode::SERVICE_UNAVAILABLE, e.to_string()).into_response(),
                    }
                }
            }),
        )
}

fn replicas_up(service: &Service) -> String {
    let mut out = "# HELP blok_objects_replica_up Whether the replica answers.\n# TYPE blok_objects_replica_up gauge\n".to_owned();
    for (member, space) in service.cluster.spaces() {
        let up = u8::from(space.is_some());
        let _ = writeln!(
            out,
            "blok_objects_replica_up{{replica=\"{}\"}} {up}",
            member.name
        );
    }
    out
}

async fn status_json(service: &Service) -> Result<serde_json::Value, StoreError> {
    // Whether the index answers is part of the status.
    let buckets = service.index.buckets().await?.len();
    let replicas: Vec<serde_json::Value> = service
        .cluster
        .spaces()
        .into_iter()
        .map(|(member, space)| {
            serde_json::json!({
                "name": member.name,
                "zone": member.zone,
                "up": space.is_some(),
                "space": space,
            })
        })
        .collect();
    Ok(serde_json::json!({
        "copies": service.cluster.copies(),
        "quorum": service.cluster.quorum(),
        "buckets": buckets,
        "replicas": replicas,
    }))
}
