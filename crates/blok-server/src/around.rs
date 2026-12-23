//! One middleware around a finished router.

use std::convert::Infallible;

use axum::Router;
use axum::extract::Request;
use axum::response::IntoResponse;
use tower::{Layer, Service};

/// `router` with `layer` around all of it, its 404s included.
///
/// `Router::layer` wraps each route instead, and axum copies a route, with every layer on it and
/// a box for each, once per request and layer: five of them cost more than the routing they
/// wrap (BLOK-257). A whole router is shared, so nothing under this layer is copied.
pub fn around<L>(router: Router, layer: L) -> Router
where
    L: Layer<Router>,
    L::Service: Service<Request, Error = Infallible> + Clone + Send + 'static,
    <L::Service as Service<Request>>::Response: IntoResponse,
    <L::Service as Service<Request>>::Future: Send + 'static,
{
    Router::new().fallback_service(layer.layer(router))
}
