//! A streamed route (ADR 0071) behind an adapter that cannot send an answer in parts (Node, Python):
//! the caller gets the same events, all at the end.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use blok_domain::Workflow;
use blok_engine::EngineBuilder;
use blok_http::live::parse_events;
use blok_http::{AnswerOptions, HttpAnswer, HttpRequest, answer, http_binding};
use serde_json::{Value, json};

async fn asked(steps: Value) -> HttpAnswer {
    let wf: Workflow = serde_json::from_value(json!({
        "name": "answers/ask",
        "trigger": { "http": { "method": "GET", "path": "/ask", "stream": {}, "errors": { "sold_out": 409 } } },
        "steps": steps,
        "result": { "events": [{ "event": "done", "data": 1 }] },
        "response": { "headers": { "x-path": "${request.path}" }, "status": "201" }
    }))
    .unwrap();
    let id = "workflows/answers/ask@1";
    let binding = http_binding(id, &wf, &BTreeMap::new()).unwrap().unwrap();
    let (engine, _) = EngineBuilder::new().workflow(id, wf).build().unwrap();
    let request = HttpRequest {
        method: "GET".to_owned(),
        params: json!({}),
        query: json!({}),
        body: json!({}),
        headers: BTreeMap::new(),
    };
    let options = AnswerOptions {
        url: Some("/ask".to_owned()),
        ..AnswerOptions::default()
    };
    Box::pin(answer(&binding, &engine, &request, &options)).await
}

fn wrote(skipped: bool) -> Value {
    let mut step = json!({ "name": "hello", "node": "answer/write@1", "inputs": { "data": "hi" }, "stream": {} });
    if skipped {
        step["if"] = json!("${request.path} == \"/other\"");
    }
    step
}

fn events(ans: &HttpAnswer) -> Vec<Value> {
    parse_events(std::str::from_utf8(ans.raw_body.as_ref().unwrap()).unwrap())
}

#[tokio::test]
async fn every_event_comes_at_the_end() {
    let done = json!({ "event": "done", "data": 1 });
    let ans = asked(json!([wrote(false)])).await;
    assert_eq!(ans.status, 201);
    let has = |name: &str, value: &str| ans.headers.iter().any(|(k, v)| k == name && v == value);
    assert!(has("content-type", "text/event-stream"), "{ans:?}");
    assert_eq!(events(&ans), [json!({ "data": "hi" }), done.clone()]);
    // Nothing written: the result alone, still a stream.
    let ans = asked(json!([wrote(true)])).await;
    assert_eq!((ans.status, events(&ans)), (201, vec![done]));
}

#[tokio::test]
async fn an_error_is_an_answer_first_and_an_event_later() {
    let fail = json!({ "fail": "sold_out", "message": "Gone." });
    let ans = asked(json!([fail, wrote(false)])).await;
    assert_eq!((ans.status, &ans.body["error"]), (409, &json!("sold_out")));
    let ans = asked(json!([wrote(false), fail])).await;
    assert_eq!(ans.status, 201);
    let events = events(&ans);
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["event"], "error");
    assert_eq!(events[1]["data"]["error"], "sold_out");
}
