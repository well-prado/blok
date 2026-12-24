//! A step's `sealed` (ADR 0068): a connection's fields from a row, opened only for the call.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, NodeContract, Workflow};
use blok_engine::{
    CallOptions, Engine, EngineBuilder, MemorySecretStore, NodeContext, NodeHandler, RunJournal,
};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};

const SEND: &str = "workflows/send@1";
const TOKEN: &str = "xoxb-of-one-customer";

#[derive(Clone)]
struct Sends(NodeContract, Arc<Mutex<Vec<BTreeMap<String, String>>>>);

#[async_trait]
impl NodeHandler for Sends {
    fn contract(&self) -> &NodeContract {
        &self.0
    }

    async fn run(&self, _input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let fields = ctx.connections.get("slack").cloned().unwrap_or_default();
        self.1.lock().unwrap().push(fields);
        Ok(json!({ "ok": true }))
    }
}

fn sends(provider: &str) -> Sends {
    let contract = json!({
        "id": "slack/send@1", "input": { "type": "object" }, "output": { "type": "object" },
        "effects": ["network"], "connections": { "slack": { "provider": provider } }
    });
    Sends(serde_json::from_value(contract).unwrap(), Arc::default())
}

fn workflow(step: &Value) -> Workflow {
    let mut send = json!({ "name": "send", "node": "slack/send@1" });
    send.as_object_mut()
        .unwrap()
        .extend(step.as_object().unwrap().clone());
    serde_json::from_value(json!({
        "name": "send", "version": "1.0.0", "steps": [send], "result": "${send}"
    }))
    .unwrap()
}

fn secrets() -> MemorySecretStore {
    let mut store = MemorySecretStore::new();
    let of = |name: &str, value: &str| BTreeMap::from([(name.to_owned(), value.to_owned())]);
    store.insert("token-key", of("secret", &"ab".repeat(32)));
    store.insert("slack-app", of("apiBase", "https://slack.test"));
    store
}

fn engine(sends: &Sends, store: &MemoryStore, step: &Value) -> Result<Engine, Vec<String>> {
    let encrypt: Workflow = serde_json::from_value(json!({
        "name": "encrypt", "version": "1.0.0",
        "steps": [{ "name": "e", "node": "crypto/encrypt@1", "connect": { "key": "token-key" },
            "inputs": { "plaintext": "${request.body.text}", "aad": "${request.body.team}" } }],
        "result": "${e.ciphertext}"
    }))
    .unwrap();
    let built = EngineBuilder::new()
        .node(Arc::new(sends.clone()))
        .workflow("workflows/encrypt@1", encrypt)
        .workflow(SEND, workflow(step))
        .secrets(Arc::new(secrets()))
        .journal(Arc::new(store.clone()))
        .build()?;
    Ok(built.0)
}

/// What the node got when the row of team `t1` holds `text`, and the run's journal as text.
async fn sent(
    step: &Value,
    text: &str,
    team: &str,
) -> (Result<BTreeMap<String, String>, BlokError>, String) {
    let (node, store) = (sends("slack"), MemoryStore::new());
    let engine = engine(&node, &store, step).unwrap();
    let body = json!({ "body": { "text": text, "team": "t1" } });
    let sealed = engine.call("workflows/encrypt@1", body).await.unwrap();
    let options = CallOptions {
        run_id: Some("run_1".to_owned()),
        ..CallOptions::default()
    };
    let body = json!({ "body": { "token": sealed, "team": team, "blank": "" } });
    let ran = engine.call_with_options(SEND, body, options).await;
    let run = store.get_run("run_1").await.unwrap();
    let done = store.get_step("run_1", "send").await.unwrap();
    let got = ran.map(|_| node.1.lock().unwrap().remove(0));
    (got, format!("{run:?} {done:?}"))
}

fn fields(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    let owned = |(k, v): &(&str, &str)| ((*k).to_owned(), (*v).to_owned());
    pairs.iter().map(owned).collect()
}

#[tokio::test]
async fn a_node_gets_the_opened_text_over_its_saved_fields_and_the_journal_never_does() {
    let step = json!({
        "connect": { "slack": "slack-app" },
        "sealed": { "slack": { "value": "${request.body.token}", "key": "token-key",
            "field": "botToken", "aad": "${request.body.team}" } }
    });
    let (got, journal) = sent(&step, TOKEN, "t1").await;
    let want = [("apiBase", "https://slack.test"), ("botToken", TOKEN)];
    assert_eq!(got.unwrap(), fields(&want));
    assert!(journal.contains("ok"), "{journal}");
    assert!(!journal.contains(TOKEN), "{journal}");
}

#[tokio::test]
async fn without_a_field_the_text_is_an_object_of_fields() {
    let step = json!({ "sealed": { "slack": { "value": "${request.body.token}", "key": "token-key",
        "aad": "${request.body.team}" } } });
    let both = r#"{"botToken":"b","appToken":"a"}"#;
    let (got, _) = sent(&step, both, "t1").await;
    assert_eq!(
        got.unwrap(),
        fields(&[("botToken", "b"), ("appToken", "a")])
    );
    let err = sent(&step, TOKEN, "t1").await.0.unwrap_err();
    assert_eq!(err.code, "sealed_connection_invalid");
    assert!(!err.message.contains(TOKEN), "{err}");
}

#[tokio::test]
async fn another_customers_row_an_empty_one_and_a_missing_key_do_not_open() {
    let sealed = |value: &str, key: &str| {
        json!({ "sealed": { "slack": { "value": value, "key": key, "field": "botToken",
            "aad": "${request.body.team}" } } })
    };
    let good = "${request.body.token}";
    let cases = [
        (sealed(good, "token-key"), "t2", "sealed_connection_invalid"),
        (
            sealed("${request.body.blank}", "token-key"),
            "t1",
            "missing_connection",
        ),
        (sealed(good, "other"), "t1", "missing_connection"),
    ];
    for (step, team, code) in cases {
        let err = sent(&step, TOKEN, team).await.0.unwrap_err();
        assert_eq!((err.code.as_str(), err.retryable), (code, false), "{err}");
    }
}

#[test]
fn the_check_refuses_what_could_not_open() {
    let problem = |provider: &str, sealed: Value| {
        let step = json!({ "sealed": sealed });
        engine(&sends(provider), &MemoryStore::new(), &step)
            .unwrap_err()
            .join("\n")
    };
    let row = "${request.body.token}";
    let cases = [
        (
            "slack",
            json!({ "slak": { "value": row, "key": "k" } }),
            "no connection of its contract",
        ),
        (
            "slack",
            json!({ "slack": { "value": TOKEN, "key": "k" } }),
            "reads nothing",
        ),
        (
            "slack",
            json!({ "slack": { "value": row, "key": "" } }),
            "needs a \"key\"",
        ),
        (
            "slack",
            json!({ "slack": { "value": "${row.token}", "key": "k" } }),
            "row",
        ),
        (
            "sql",
            json!({ "slack": { "value": row, "key": "k" } }),
            "is a database",
        ),
    ];
    for (provider, sealed, says) in cases {
        let found = problem(provider, sealed);
        assert!(found.contains(says), "{says}: {found}");
    }
}
