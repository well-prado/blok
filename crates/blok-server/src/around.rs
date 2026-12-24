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

#[cfg(test)]
mod tests {
    use axum::body::{Body, to_bytes};
    use axum::extract::{MatchedPath, Path};
    use axum::http::StatusCode;
    use axum::middleware::{Next, from_fn};
    use axum::response::Response;
    use axum::routing::get;
    use tower::ServiceExt;

    use super::*;

    async fn mark(req: Request, next: Next) -> Response {
        let mut res = next.run(req).await;
        res.headers_mut().append("x-mark", "1".parse().unwrap());
        res
    }

    #[tokio::test]
    async fn a_wrapped_router_routes_as_before_and_every_answer_passes_the_layers() {
        let show = |path: MatchedPath, Path(id): Path<String>| async move {
            format!("{} {id}", path.as_str())
        };
        let inner = Router::new().route("/orders/:id", get(show));
        let app = around(around(inner, from_fn(mark)), from_fn(mark));
        let ask = |method: &'static str, path: &'static str| {
            let req = Request::builder().method(method).uri(path);
            app.clone().oneshot(req.body(Body::empty()).unwrap())
        };
        for (method, path, status, body) in [
            ("GET", "/orders/7", StatusCode::OK, "/orders/:id 7"),
            ("GET", "/none", StatusCode::NOT_FOUND, ""),
            ("GET", "/", StatusCode::NOT_FOUND, ""),
            ("POST", "/orders/7", StatusCode::METHOD_NOT_ALLOWED, ""),
        ] {
            let res = ask(method, path).await.unwrap();
            assert_eq!(res.status(), status, "{method} {path}");
            assert_eq!(res.headers().get_all("x-mark").iter().count(), 2);
            let bytes = to_bytes(res.into_body(), 1024).await.unwrap();
            assert_eq!(bytes, body, "{method} {path}");
        }
    }
}
