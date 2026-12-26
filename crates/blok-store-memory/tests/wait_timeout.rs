//! BLOK-420: a `wait` whose timeout passes goes on when it says so, and a replay goes the same way;
//! its event and timeout may come from the run.
#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, ErrorCategory, JsonSchema, NodeContract};
use blok_engine::{
    CODE_WAIT_TIMEOUT, CallOptions, Clock, Engine, EngineBuilder, FixedClock, NodeContext,
    NodeHandler, RunJournal, RunStatus, SignalTarget,
};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};

/// Keeps what it is given; `down` makes it fail for a passing reason.
struct Note {
    contract: NodeContract,
    seen: Arc<Mutex<Vec<Value>>>,
    down: Arc<AtomicBool>,
}

#[async_trait]
impl NodeHandler for Note {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
        if self.down.load(Ordering::SeqCst) {
            let down = BlokError::new("down", "Later.", "ext/note@1", ErrorCategory::Dependency);
            return Err(down.with_retryable(true));
        }
        self.seen.lock().unwrap().push(input);
        Ok(json!({}))
    }
}

struct Bed {
    store: Arc<MemoryStore>,
    clock: Arc<FixedClock>,
    seen: Arc<Mutex<Vec<Value>>>,
    down: Arc<AtomicBool>,
    engine: Engine,
}

impl Bed {
    fn new(on_timeout: &str) -> Self {
        let store = Arc::new(MemoryStore::new());
        let clock = Arc::new(FixedClock::new(1_000_000));
        let (seen, down) = (Arc::default(), Arc::<AtomicBool>::default());
        let mut contract = NodeContract::new("ext/note@1", JsonSchema::any(), JsonSchema::any());
        contract.effects = vec!["mail".to_owned()];
        let note = Note {
            contract,
            seen: Arc::clone(&seen),
            down: Arc::clone(&down),
        };
        let body = |field: &str| format!("${{request.body.{field}}}");
        let workflow = json!({ "name": "Ask", "steps": [
            { "name": "first", "wait": { "event": format!("answer:{}", body("id")),
                "timeout": body("time"), "onTimeout": on_timeout } },
            { "name": "note", "node": "ext/note@1", "inputs": {
                "late": "${first.timedOut}", "said": "${first.payload}" } },
            { "name": "second", "wait": { "event": format!("answer:{}", body("id")),
                "timeout": "1h", "onTimeout": on_timeout } }],
            "result": "${second}" });
        let (engine, _) = EngineBuilder::new()
            .node(Arc::new(note))
            .workflow("workflows/ask@1", serde_json::from_value(workflow).unwrap())
            .clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .build()
            .unwrap();
        Self {
            store,
            clock,
            seen,
            down,
            engine,
        }
    }

    async fn call(&self) -> Result<Value, BlokError> {
        let options = CallOptions {
            run_id: Some("r1".to_owned()),
            ..CallOptions::default()
        };
        let input = json!({ "body": { "id": "a1", "time": "3d" } });
        self.engine
            .call_with_options("workflows/ask@1", input, options)
            .await
    }

    async fn signal(&self, name: &str, payload: Value) {
        let to = SignalTarget::Run("r1".to_owned());
        let now = self.clock.now_ms();
        self.store
            .signal(&to, name, &payload, name, now)
            .await
            .unwrap();
    }

    async fn status(&self) -> RunStatus {
        self.store.get_run("r1").await.unwrap().unwrap().status
    }
}

const DAY_MS: u64 = 86_400_000;

#[tokio::test]
async fn a_late_answer_goes_to_the_next_wait_even_after_a_replay() {
    let bed = Bed::new("continue");
    bed.call().await.unwrap_err();
    // Another question's answer does not end this wait, nor does a day too early.
    bed.signal("answer:a2", json!("no")).await;
    bed.clock.advance_ms(3 * DAY_MS - 1);
    bed.call().await.unwrap_err();
    assert_eq!(bed.status().await, RunStatus::Waiting);

    // The step after the timeout fails, the answer lands, and the replay still finds it late.
    bed.clock.advance_ms(1);
    bed.down.store(true, Ordering::SeqCst);
    bed.call().await.unwrap_err();
    bed.signal("answer:a1", json!("yes")).await;
    bed.down.store(false, Ordering::SeqCst);
    bed.clock.advance_ms(DAY_MS / 24);
    let out = bed.call().await.unwrap();
    assert_eq!(
        *bed.seen.lock().unwrap(),
        [json!({ "late": true, "said": null })]
    );
    assert_eq!(
        (&out["payload"], &out["timedOut"]),
        (&json!("yes"), &json!(false))
    );
}

#[tokio::test]
async fn without_continue_the_run_fails() {
    let bed = Bed::new("fail");
    bed.call().await.unwrap_err();
    bed.clock.advance_ms(3 * DAY_MS);
    assert_eq!(bed.call().await.unwrap_err().code, CODE_WAIT_TIMEOUT);
    assert_eq!(bed.status().await, RunStatus::Failed);
}
