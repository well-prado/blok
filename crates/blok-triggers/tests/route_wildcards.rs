//! BLOK-361: a path ending in `*name` is served, and a path the router refuses is an error that
//! names the route, never a panic. BLOK-360: `requireBody`.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use blok_http::{HttpBinding, http_binding};
use blok_triggers::{AxumHttpConfig, build_http_router, check_routes};
use serde_json::{Value, json};
use tower::ServiceExt;

struct Noop(NodeContract);

#[async_trait]
impl NodeHandler for Noop {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({}))
    }
}

fn workflow(http: &Value, result: &Value) -> Workflow {
    let wf = json!({ "name": "w", "trigger": { "http": http },
        "steps": [{ "name": "noop", "node": "test/noop@1" }], "result": result });
    serde_json::from_value(wf).unwrap()
}

fn app(routes: &[(Value, Value)]) -> Router {
    let noop = json!({ "id": "test/noop@1", "input": { "type": "object" }, "output": { "type": "object" } });
    let noop = serde_json::from_value(noop).unwrap();
    let mut engine = EngineBuilder::new().node(Arc::new(Noop(noop)));
    let mut bindings = Vec::new();
    for (n, (http, result)) in routes.iter().enumerate() {
        let id = format!("workflows/w{n}@1");
        let wf = workflow(http, result);
        bindings.push(http_binding(&id, &wf, &BTreeMap::new()).unwrap().unwrap());
        engine = engine.workflow(id, wf);
    }
    check_routes(&bindings).unwrap();
    let engine = Arc::new(engine.build().unwrap().0);
    build_http_router(bindings, &engine, &AxumHttpConfig::default())
}

async fn ask(app: &Router, method: &str, uri: &str, body: &str) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .body(Body::from(body.to_owned()))
        .unwrap();
    let answer = app.clone().oneshot(request).await.unwrap();
    let status = answer.status().as_u16();
    let bytes = to_bytes(answer.into_body(), 4096).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn a_wildcard_takes_the_rest_of_the_address() {
    let get = |path: &str| json!({ "method": "GET", "path": path });
    let app = app(&[
        (
            get("/packets/*name"),
            json!({ "name": "${request.params.name}" }),
        ),
        (get("/packets/latest"), json!({ "name": "the newest" })),
        (
            get("/runs/:run/spans/*rest"),
            json!({ "name": "${request.params.run} ${request.params.rest}" }),
        ),
        (
            json!({ "method": "PUT", "path": "/packets/*file" }),
            json!({ "name": "put ${request.params.file}" }),
        ),
    ]);
    for (method, uri, name) in [
        ("GET", "/packets/a", "a"),
        ("GET", "/packets/a/b%20c.json", "a/b c.json"),
        ("GET", "/packets/a/", "a/"),
        ("GET", "/packets/latest", "the newest"),
        ("GET", "/runs/r1/spans/x/y", "r1 x/y"),
        ("PUT", "/packets/a/b", "put a/b"),
    ] {
        let (status, body) = ask(&app, method, uri, "").await;
        assert_eq!(
            (status, &body["name"]),
            (200, &json!(name)),
            "{method} {uri}"
        );
    }
    assert_eq!(ask(&app, "GET", "/packets", "").await.0, 404);
}

#[test]
fn a_path_the_router_refuses_is_an_error_with_its_route() {
    let told = |paths: &[&str]| {
        let bindings: Vec<HttpBinding> = paths
            .iter()
            .enumerate()
            .map(|(n, path)| {
                let wf = workflow(&json!({ "method": "GET", "path": path }), &json!({}));
                let id = format!("workflows/w{n}@1");
                http_binding(&id, &wf, &BTreeMap::new()).unwrap().unwrap()
            })
            .collect();
        check_routes(&bindings).map_err(|p| (p.workflow_id, p.code, p.message))
    };
    assert_eq!(
        told(&["/x/*name", "/x", "/x/a", "/y/:id", "/y/:other/z"]),
        Ok(())
    );
    let (id, code, message) = told(&["/x/:id", "/x/*name"]).unwrap_err();
    assert_eq!(
        (id.as_str(), code),
        ("workflows/w1@1", "invalid_http_route")
    );
    assert!(
        message.contains("GET /x/*name: GET /x/:id takes the same addresses"),
        "{message}"
    );
    let (_, code, message) = told(&["/x/*name/more"]).unwrap_err();
    assert_eq!(code, "invalid_http_route");
    assert!(message.contains("whole last part"), "{message}");
    assert_eq!(
        told(&["/x/:a", "/x/:b/"]).unwrap_err().1,
        "duplicate_http_route"
    );
}

#[tokio::test]
async fn a_route_may_require_a_body() {
    let schema = json!({ "type": "object", "properties": { "n": { "type": "integer" } } });
    let route = |path: &str, more: Value| {
        let mut http = json!({ "method": "POST", "path": path, "body": schema });
        http.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        (http, json!({ "ok": true }))
    };
    let app = app(&[
        route("/loose", json!({})),
        route("/strict", json!({ "requireBody": true })),
        route(
            "/own",
            json!({ "requireBody": true, "errorBody": {
            "body": { "error": "${message}" },
            "codes": { "body_required": { "status": 400, "body": { "error": "Send a body" } } }
        } }),
        ),
    ]);
    for none in ["", "null"] {
        assert_eq!(ask(&app, "POST", "/loose", none).await.0, 200, "{none:?}");
        let (status, body) = ask(&app, "POST", "/strict", none).await;
        assert_eq!(
            (status, &body["error"]),
            (422, &json!("invalid_request")),
            "{none:?}"
        );
        assert_eq!(body["message"], "The request has no body.");
        let own = ask(&app, "POST", "/own", none).await;
        assert_eq!(own, (400, json!({ "error": "Send a body" })), "{none:?}");
    }
    assert_eq!(ask(&app, "POST", "/strict", "{}").await.0, 200);
    assert_eq!(ask(&app, "POST", "/own", r#"{"n":"x"}"#).await.0, 422);
}
