//! A workflow's `response`: headers and cookies from the run on the http answer, documented in
//! `OpenAPI`, checked at build, and left out of what a parent workflow receives.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
use blok_http::{AnswerOptions, HttpRequest, answer, http_binding, openapi_document};
use serde_json::{Value, json};

/// Signs a user in: their id and a session token.
struct Login(NodeContract);

#[async_trait]
impl NodeHandler for Login {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        Ok(json!({ "user": "u1", "token": input["token"], "ttl": 3600 }))
    }
}

fn login() -> Arc<Login> {
    Arc::new(Login(
        serde_json::from_value(json!({
            "id": "auth/login@1",
            "input": { "type": "object", "properties": { "token": { "type": "string" } } },
            "output": { "type": "object", "additionalProperties": false,
                "required": ["user", "token", "ttl"],
                "properties": { "user": { "type": "string" }, "token": { "type": "string" },
                    "ttl": { "type": "integer" } } }
        }))
        .unwrap(),
    ))
}

fn workflow(response: &Value) -> Workflow {
    serde_json::from_value(json!({
        "name": "login", "version": "1.0.0",
        "trigger": { "http": { "method": "POST", "path": "/login", "status": 201 } },
        "steps": [{ "name": "signin", "node": "auth/login@1",
            "inputs": { "token": "${request.body.token}" } }],
        "result": { "user": "${signin.user}" },
        "response": response
    }))
    .unwrap()
}

fn session() -> Value {
    json!({
        "headers": { "Location": "/users/${signin.user}" },
        "cookies": { "sid": { "value": "${signin.token}", "maxAge": 3600 } }
    })
}

#[tokio::test]
async fn the_http_answer_carries_the_runs_headers_and_cookies() {
    let wf = workflow(&session());
    let (engine, shapes) = EngineBuilder::new()
        .node(login())
        .workflow("workflows/login@1", wf.clone())
        .build()
        .unwrap();
    let binding = http_binding("workflows/login@1", &wf, &BTreeMap::new())
        .unwrap()
        .unwrap();
    let post = |token: &str| HttpRequest {
        method: "POST".to_owned(),
        body: json!({ "token": token }),
        ..HttpRequest::default()
    };

    let ok = answer(&binding, &engine, &post("t.1-x"), &AnswerOptions::default()).await;
    assert_eq!((ok.status, &ok.body), (201, &json!({ "user": "u1" })));
    let mut headers = ok.headers.clone();
    headers.sort();
    assert_eq!(
        headers,
        vec![
            ("Location".to_owned(), "/users/u1".to_owned()),
            // No cache may keep the session (BLOK-762).
            ("cache-control".to_owned(), "private, no-store".to_owned()),
            (
                "set-cookie".to_owned(),
                "sid=t.1-x; Path=/; Max-Age=3600; HttpOnly; Secure; SameSite=Lax".to_owned()
            ),
        ]
    );

    // A token that would split the header is refused, and the answer does not echo it.
    let bad = answer(
        &binding,
        &engine,
        &post("x; Domain=evil"),
        &AnswerOptions::default(),
    )
    .await;
    assert_eq!(bad.status, 500, "{}", bad.body);
    assert!(!bad.body.to_string().contains("evil"), "{}", bad.body);

    let doc = openapi_document("t", "1", &[("workflows/login@1".to_owned(), wf)], &shapes);
    let created = &doc["paths"]["/login"]["post"]["responses"]["201"];
    assert_eq!(
        created["headers"]["Set-Cookie"]["schema"]["type"], "string",
        "{created}"
    );
    assert_eq!(
        created["content"]["application/json"]["schema"]["properties"]["user"]["type"],
        "string"
    );
}

/// BLOK-336: how long a session lasts may come from the run.
#[tokio::test]
async fn a_cookies_max_age_may_come_from_the_run() {
    let answered = async |max_age: &str| {
        let wf = workflow(&json!({ "cookies": {
            "sid": { "value": "${signin.token}", "maxAge": max_age } } }));
        let (engine, _) = EngineBuilder::new()
            .node(login())
            .workflow("workflows/login@1", wf.clone())
            .build()
            .unwrap();
        let binding = http_binding("workflows/login@1", &wf, &BTreeMap::new())
            .unwrap()
            .unwrap();
        let post = HttpRequest {
            method: "POST".to_owned(),
            body: json!({ "token": "t" }),
            ..HttpRequest::default()
        };
        answer(&binding, &engine, &post, &AnswerOptions::default()).await
    };
    let from_run = Box::pin(answered("${signin.ttl}")).await;
    assert_eq!(
        from_run.headers[0].1,
        "sid=t; Path=/; Max-Age=3600; HttpOnly; Secure; SameSite=Lax"
    );
    // Nothing to read: a cookie for the browser session.
    let none = Box::pin(answered("${request.body.ttl}")).await;
    assert_eq!(
        none.headers[0].1,
        "sid=t; Path=/; HttpOnly; Secure; SameSite=Lax"
    );
    // Not seconds: refused, never a cookie that lasts something else.
    let bad = Box::pin(answered("${signin.user}")).await;
    assert_eq!(bad.status, 500, "{}", bad.body);
    assert!(bad.headers.is_empty(), "{:?}", bad.headers);
}

/// BLOK-334: a `fail` with a `field` names it in JSON as the body schema's 422 does.
#[tokio::test]
async fn a_refusal_that_names_a_field_answers_it_in_fields() {
    let mut raw = serde_json::to_value(workflow(&json!({}))).unwrap();
    raw["trigger"]["http"]["errors"] = json!({ "email_taken": 409, "closed": 409 });
    raw["steps"] = json!([
        { "fail": "email_taken", "message": "Taken.", "field": "email",
          "if": "${request.body.email} == 'a@b.co'" },
        { "fail": "closed", "message": "Closed." }
    ]);
    raw["result"] = json!({});
    let wf: Workflow = serde_json::from_value(raw).unwrap();
    let (engine, _) = EngineBuilder::new()
        .workflow("workflows/login@1", wf.clone())
        .build()
        .unwrap();
    let binding = http_binding("workflows/login@1", &wf, &BTreeMap::new())
        .unwrap()
        .unwrap();
    let post = async |email: &str| {
        let request = HttpRequest {
            method: "POST".to_owned(),
            body: json!({ "email": email }),
            ..HttpRequest::default()
        };
        answer(&binding, &engine, &request, &AnswerOptions::default()).await
    };
    let taken = post("a@b.co").await;
    assert_eq!(taken.status, 409);
    assert_eq!(taken.body["fields"], json!({ "email": "Taken." }));
    assert!(post("x@b.co").await.body.get("fields").is_none());
}

#[tokio::test]
async fn a_route_may_answer_null_for_what_reads_nothing() {
    for (response, want) in [
        (json!({}), json!({ "note": {} })),
        (
            json!({ "absentAsNull": true }),
            json!({ "token": null, "note": { "first": null } }),
        ),
    ] {
        let mut wf = workflow(&response);
        wf.result = Some(json!({
            "token": "${request.body.items.0}",
            "note": { "first": "${request.body.note}" }
        }));
        let (engine, _) = EngineBuilder::new()
            .node(login())
            .workflow("workflows/login@1", wf.clone())
            .build()
            .unwrap();
        let binding = http_binding("workflows/login@1", &wf, &BTreeMap::new());
        let post = HttpRequest {
            method: "POST".to_owned(),
            body: json!({ "token": "t", "items": [] }),
            ..HttpRequest::default()
        };
        let binding = binding.unwrap().unwrap();
        let ans = answer(&binding, &engine, &post, &AnswerOptions::default()).await;
        assert_eq!((ans.status, ans.body), (201, want));
    }
}

#[test]
fn a_response_is_checked_before_any_run() {
    let mut bad = session();
    bad["headers"]["Set-Cookie"] = json!("a=b");
    bad["headers"]["Location"] = json!("/users/${signin.nobody}");
    bad["page"] = json!("Users/Show");
    bad["absentAsNull"] = json!(true);
    bad["cookies"]["bad name"] = json!({ "value": "x" });
    bad["cookies"]["cross"] = json!({ "value": "x", "sameSite": "None", "secure": false });
    let mut no_http = workflow(&json!({ "headers": { "X-A": "b" } }));
    no_http.trigger = None;
    let problems = EngineBuilder::new()
        .node(login())
        .workflow("workflows/login@1", workflow(&bad))
        .workflow("workflows/quiet@1", no_http)
        .build()
        .err()
        .unwrap_or_default()
        .join("\n");
    for expected in [
        "response header \"Set-Cookie\": is not a header name",
        "\"signin\" has no field \"nobody\"",
        "response cookie \"bad name\": is not a cookie name",
        "response cookie \"cross\": sameSite \"None\" needs secure",
        "needs an http trigger",
        "\"page\" and \"absentAsNull\"",
    ] {
        assert!(
            problems.contains(expected),
            "{expected} not in:\n{problems}"
        );
    }
}

/// BLOK-347: a reader of the document sees which type a body must have, and what another gets.
#[test]
fn the_document_names_the_one_content_type_a_route_takes() {
    let post = |accept: &str| {
        let wf: Workflow = serde_json::from_value(json!({
            "name": "refund",
            "trigger": { "http": { "method": "POST", "path": "/refunds", "accept": accept,
                "body": { "type": "object", "properties": { "amount": { "type": "integer" } } } } },
            "steps": [{ "name": "s", "node": "data/map@1", "inputs": { "ok": true } }]
        }))
        .unwrap();
        let all = [("workflows/refund@1".to_owned(), wf)];
        openapi_document("t", "1", &all, &BTreeMap::new())["paths"]["/refunds"]["post"].clone()
    };
    let one = post("application/vnd.api+json");
    assert!(one["requestBody"]["content"]["application/vnd.api+json"].is_object());
    assert!(one["responses"]["415"].is_object(), "{one}");
    let any = post("*/*");
    assert!(any["requestBody"]["content"]["application/json"].is_object());
    assert!(any["responses"]["415"].is_null(), "{any}");
}
