//! BLOK-244: one workflow answers its trigger's route and every alias, by the same guards.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::Request;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use blok_http::{http_binding, openapi_document};
use blok_triggers::{AxumHttpConfig, build_http_router};
use serde_json::{Value, json};
use tower::ServiceExt;

const ORDER: &str = "workflows/orders/update@1";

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

fn echo() -> Arc<Echo> {
    let id = json!({ "type": "object", "properties": { "id": { "type": "string" } },
                     "required": ["id"], "additionalProperties": false });
    let contract = json!({ "id": "test/echo@1", "input": id, "output": id });
    Arc::new(Echo(serde_json::from_value(contract).unwrap()))
}

fn workflow(aliases: &Value, limit: u32) -> Workflow {
    serde_json::from_value(json!({
        "name": "orders/update",
        "trigger": { "http": {
            "method": "PATCH", "path": "/orders/:id", "aliases": aliases,
            "rateLimit": { "limit": limit, "per": "1h", "by": "ip" }
        } },
        "steps": [{ "name": "run", "node": "test/echo@1", "inputs": { "id": "${request.params.id}" } }],
        "result": "${run}"
    }))
    .unwrap()
}

fn app(wf: &Workflow) -> Router {
    let (engine, _) = EngineBuilder::new()
        .node(echo())
        .workflow(ORDER, wf.clone())
        .build()
        .unwrap();
    let binding = http_binding(ORDER, wf, &BTreeMap::new()).unwrap().unwrap();
    build_http_router(vec![binding], &Arc::new(engine), &AxumHttpConfig::default())
}

async fn call(app: &Router, method: &str, path: &str) -> (u16, Value) {
    let request = Request::builder().method(method).uri(path);
    let res = app
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status().as_u16();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn problems(workflows: Vec<(&str, Workflow)>) -> String {
    let mut builder = EngineBuilder::new().node(echo());
    for (id, wf) in workflows {
        builder = builder.workflow(id, wf);
    }
    builder.build().err().unwrap_or_default().join(" | ")
}

#[tokio::test]
async fn every_route_runs_the_workflow_and_they_share_one_rate_limit() {
    let aliases = json!([
        { "method": "PUT" },
        { "path": "/v1/orders/:id" },
        { "method": "POST", "path": "/v1/shops/:shop/orders/:id" }
    ]);
    let app = app(&workflow(&aliases, 5));
    let ok = |id: &str| (200, json!({ "id": id }));
    assert_eq!(call(&app, "PATCH", "/orders/1").await, ok("1"));
    assert_eq!(call(&app, "PUT", "/orders/2/").await, ok("2"));
    assert_eq!(call(&app, "PATCH", "/v1/orders/3").await, ok("3"));
    assert_eq!(call(&app, "POST", "/v1/shops/9/orders/4").await, ok("4"));
    // What an alias leaves out is the trigger's, not any method.
    assert_eq!(call(&app, "PUT", "/v1/orders/3").await.0, 405);
    assert_eq!(call(&app, "PATCH", "/orders/5").await, ok("5"));
    // Five calls over four routes: the limit is the workflow's, so no alias gets round it.
    assert_eq!(call(&app, "PUT", "/orders/6").await.0, 429);
}

#[test]
fn check_refuses_an_alias_without_the_parameters_a_taken_route_and_an_empty_one() {
    let of = |aliases: Value| vec![(ORDER, workflow(&aliases, 5))];
    assert_eq!(problems(of(json!([{ "path": "/v1/orders/:id" }]))), "");
    let missing = problems(of(json!([{ "path": "/v1/orders/:order_id" }])));
    assert!(missing.contains("has no \":id\""), "{missing}");
    let empty = problems(of(json!([{}])));
    assert!(empty.contains("alias is empty"), "{empty}");
    let relative = problems(of(json!([{ "path": "v1/:id" }])));
    assert!(relative.contains("starts with \"/\""), "{relative}");

    let mut other = workflow(&json!([]), 5);
    let http = other.trigger.as_mut().unwrap().http.as_mut().unwrap();
    http.path = "/v1/orders/:number".to_owned();
    let mut both = of(json!([{ "path": "/v1/orders/:id" }]));
    both.push(("workflows/orders/other@1", other));
    let taken = problems(both);
    assert!(taken.contains("both answer PATCH /v1/orders/"), "{taken}");
}

#[test]
fn openapi_lists_every_route_with_an_operation_id_of_its_own() {
    let wf = workflow(
        &json!([{ "method": "PUT" }, { "path": "/v1/orders/:id" }]),
        5,
    );
    let doc = openapi_document("Shop", "1", &[(ORDER.to_owned(), wf)], &BTreeMap::new());
    let id = |path: &str, method: &str| doc["paths"][path][method]["operationId"].clone();
    assert_eq!(id("/orders/{id}", "patch"), json!(ORDER));
    assert_eq!(id("/orders/{id}", "put"), json!(format!("{ORDER}#2")));
    assert_eq!(id("/v1/orders/{id}", "patch"), json!(format!("{ORDER}#3")));
}
