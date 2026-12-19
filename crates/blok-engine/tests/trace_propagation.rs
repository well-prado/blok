//! A run that calls another service hands it the run's `traceparent` (ADR 0031): the service
//! called lands in the caller's trace, as a child of the caller's execution, whether the caller
//! came with a `traceparent` or not.
#![allow(clippy::unwrap_used)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, Workflow};
use blok_engine::trace_context::{TraceContext, run_trace_id, segment_span_id, with_trace};
use blok_engine::{
    EngineBuilder, HttpCall, HttpClient, HttpFault, HttpReply, TraceQuery, TraceRun, TraceSpan,
    TraceStore,
};
use serde_json::json;

#[derive(Default)]
struct Recorder {
    calls: Mutex<Vec<HttpCall>>,
    runs: Mutex<Vec<TraceRun>>,
}

#[async_trait]
impl HttpClient for Recorder {
    async fn send(&self, call: HttpCall) -> Result<HttpReply, HttpFault> {
        self.calls.lock().unwrap().push(call);
        Ok(HttpReply {
            status: 200,
            headers: vec![("content-type".to_owned(), "application/json".to_owned())],
            body: b"{}".to_vec(),
        })
    }
}

#[async_trait]
impl TraceStore for Recorder {
    async fn save_run(&self, run: &TraceRun) -> Result<(), BlokError> {
        self.runs.lock().unwrap().push(run.clone());
        Ok(())
    }
    async fn save_span(&self, _: &TraceSpan) -> Result<(), BlokError> {
        Ok(())
    }
    async fn query_runs(&self, _: &TraceQuery) -> Result<Vec<TraceRun>, BlokError> {
        Ok(Vec::new())
    }
    async fn get_spans(&self, _: &str) -> Result<Vec<TraceSpan>, BlokError> {
        Ok(Vec::new())
    }
}

const CALLER: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

fn checkout() -> Workflow {
    serde_json::from_value(json!({ "name": "checkout", "version": "1.0.0", "steps": [
        { "name": "charge", "node": "http/request@1",
          "inputs": { "method": "POST", "service": "payments", "path": "/charges",
                      "idempotencyHeader": "Idempotency-Key" } }
    ] }))
    .unwrap()
}

async fn run_checkout(incoming: Option<TraceContext>) -> (TraceContext, TraceRun) {
    let rec = Arc::new(Recorder::default());
    let (engine, _) = EngineBuilder::new()
        .http(Arc::clone(&rec) as Arc<dyn HttpClient>)
        .trace_store(Arc::clone(&rec) as Arc<dyn TraceStore>)
        .services([("payments", "http://ca-shop-payments")])
        .workflow("workflows/checkout@1", checkout())
        .build()
        .unwrap();
    with_trace(incoming, engine.call("workflows/checkout@1", json!({})))
        .await
        .unwrap();
    let call = rec.calls.lock().unwrap()[0].clone();
    assert_eq!(call.url, "http://ca-shop-payments/charges");
    let header = call
        .headers
        .iter()
        .find(|(k, _)| k == "traceparent")
        .map(|(_, v)| v.clone())
        .unwrap();
    let run = rec.runs.lock().unwrap()[0].clone();
    (TraceContext::parse(&header).unwrap(), run)
}

#[tokio::test]
async fn the_service_called_joins_the_callers_trace_under_its_execution() {
    let incoming = TraceContext::parse(CALLER).unwrap();
    let (sent, run) = run_checkout(Some(incoming)).await;
    assert_eq!(sent.trace_id, incoming.trace_id, "same trace as the caller");
    assert_eq!(
        sent.span_id,
        segment_span_id(&run.run_id, run.started_at_ms),
        "the parent is the execution span the exporter writes for this run"
    );
}

#[tokio::test]
async fn a_run_with_no_incoming_trace_starts_its_own_and_hands_it_on() {
    let (sent, run) = run_checkout(None).await;
    assert_eq!(sent.trace_id, run_trace_id(&run.run_id));
    assert!(sent.sampled);
}
