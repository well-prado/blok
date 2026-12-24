//! What a sandbox reads about itself: `GET http://<its gateway>:9180/env`. The answer goes by the
//! address the request comes from, which a sandbox cannot forge: it has a network of its own and no
//! capability to send packets by hand.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, PoisonError, RwLock};

use axum::extract::{ConnectInfo, State};
use axum::http::StatusCode;
use axum::http::header::CONNECTION;
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;
use axum::{Json, Router};
use blok_cloud_core::sandbox::{METADATA_PORT, sandbox_address};
use serde_json::{Map, Value};

use crate::{Result, note};

/// The metadata of the sandboxes, by address.
#[derive(Debug, Clone, Default)]
pub struct Metadata {
    by_address: Arc<RwLock<HashMap<IpAddr, Map<String, Value>>>>,
}

impl Metadata {
    pub fn set(&self, slot: u16, values: Map<String, Value>) {
        if let Ok(address) = sandbox_address(slot).parse() {
            let mut all = self
                .by_address
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            all.insert(address, values);
        }
    }

    pub fn clear(&self, slot: u16) {
        if let Ok(address) = sandbox_address(slot).parse::<IpAddr>() {
            let mut all = self
                .by_address
                .write()
                .unwrap_or_else(PoisonError::into_inner);
            all.remove(&address);
        }
    }

    pub fn get(&self, address: IpAddr) -> Option<Map<String, Value>> {
        let all = self
            .by_address
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        all.get(&address.to_canonical()).cloned()
    }

    /// Serves it on every address of the host: the firewall lets only sandboxes in, and an address
    /// that is not one gets 404.
    pub async fn serve(self) -> Result<()> {
        let listener = tokio::net::TcpListener::bind(("0.0.0.0", METADATA_PORT)).await?;
        let app = Router::new()
            .route("/env", get(env))
            .with_state(self)
            .into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).await {
                note(&format!("sandbox metadata: {e}"));
            }
        });
        Ok(())
    }
}

async fn env(State(all): State<Metadata>, ConnectInfo(from): ConnectInfo<SocketAddr>) -> Response {
    all.get(from.ip()).map_or_else(
        || StatusCode::NOT_FOUND.into_response(),
        // One connection each: a kept one would be dead after a freeze, and the first read of a process
        // that woke would fail on it.
        |values| ([(CONNECTION, "close")], Json(values)).into_response(),
    )
}
