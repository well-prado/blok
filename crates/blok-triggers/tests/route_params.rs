//! BLOK-230: two methods of one path may name its parameters differently. `serve` used to panic
//! while it registered the second, after `blokctl check` had accepted both.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use blok_http::http_binding;
use blok_triggers::{AxumHttpConfig, build_http_router, path_shape};
use serde_json::{Value, json};
use tower::ServiceExt;

struct Echo(NodeContract);

#[async_trait]
impl NodeHandler for Echo {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(input)
    }
}

/// A route that answers its two parameters as `{ "a": first, "b": second }`.
fn route(method: &str, path: &str, first: &str, second: &str) -> Workflow {
    serde_json::from_value(json!({
        "name": "route",
        "trigger": { "http": { "method": method, "path": path } },
        "steps": [{ "name": "seen", "node": "test/echo@1", "inputs": {
            "a": format!("${{request.params.{first}}}"),
            "b": format!("${{request.params.{second}}}")
        } }],
        "result": "${seen}"
    }))
    .unwrap()
}

#[tokio::test]
async fn each_method_of_a_path_reads_its_parameters_by_its_own_names() {
    let echo: NodeContract = serde_json::from_value(json!({
        "id": "test/echo@1",
        "input": { "type": "object", "required": ["a", "b"], "additionalProperties": false,
                   "properties": { "a": { "type": "string" }, "b": { "type": "string" } } },
        "output": { "type": "object", "additionalProperties": false,
                    "properties": { "a": { "type": "string" }, "b": { "type": "string" } } }
    }))
    .unwrap();
    let routes = [
        (
            "workflows/read@1",
            route("GET", "/p/:project_id/:pk/bulk", "project_id", "pk"),
        ),
        // The names swapped: a parameter goes by its place in the path.
        (
            "workflows/write@1",
            route("POST", "/p/:pk/:project_id/bulk/", "pk", "project_id"),
        ),
    ];
    let mut engine = EngineBuilder::new().node(Arc::new(Echo(echo)));
    let mut bindings = Vec::new();
    for (id, workflow) in routes {
        bindings.push(
            http_binding(id, &workflow, &BTreeMap::new())
                .unwrap()
                .unwrap(),
        );
        engine = engine.workflow(id, workflow);
    }
    let engine = Arc::new(engine.build().unwrap().0);
    let app = build_http_router(bindings, &engine, &AxumHttpConfig::default());

    for (method, uri) in [
        ("GET", "/p/one/two/bulk"),
        ("POST", "/p/one/two/bulk"),
        ("POST", "/p/one/two/bulk/"),
    ] {
        let request = Request::builder()
            .method(method)
            .uri(uri)
            .body(Body::empty())
            .unwrap();
        let answer = app.clone().oneshot(request).await.unwrap();
        assert_eq!(answer.status(), 200, "{method} {uri}");
        let body = to_bytes(answer.into_body(), 4096).await.unwrap();
        let body: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body, json!({ "a": "one", "b": "two" }), "{method} {uri}");
    }
}

#[test]
fn a_path_shape_leaves_the_parameter_names_out() {
    assert_eq!(path_shape("/a/:id/b/:x").0, path_shape("/a/:pk/b/:y").0);
    assert_ne!(path_shape("/a/:id/b").0, path_shape("/a/id/b").0);
    assert_eq!(path_shape("/a/:id/*rest").1, ["id", "rest"]);
}
