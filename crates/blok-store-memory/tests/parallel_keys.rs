//! Blocks side by side in a `parallel` keep step keys of their own (BLOK-461), and a run that was
//! open when that came keeps the keys it had already written: nothing it did runs again.
#![allow(clippy::unwrap_used)]

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use blok_domain::{BlokError, CODE_WORKFLOW_SUSPENDED, NodeContract, Workflow};
use blok_engine::{
    CallOptions, EngineBuilder, Fence, NodeContext, NodeHandler, RunJournal, RunRecord, RunStatus,
};
use blok_store_memory::MemoryStore;
use serde_json::{Value, json};

struct Act {
    contract: NodeContract,
    calls: AtomicU32,
    keys: Mutex<Vec<String>>,
}

#[async_trait]
impl NodeHandler for Act {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, _input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let key = ctx.step_key.clone().unwrap();
        self.keys.lock().unwrap().push(key);
        Ok(json!({}))
    }
}

const ID: &str = "workflows/side@1";

fn workflow() -> Workflow {
    let act = |name: &str| json!({ "name": name, "node": "ext/act@1", "inputs": {} });
    let block = |name: &str| json!({ "conditions": [{ "else": [act(name)] }] });
    serde_json::from_value(json!({
        "name": "side",
        "steps": [
            { "parallel": [block("a"), block("b")] },
            { "name": "go", "wait": { "event": "go" } },
            act("end")
        ]
    }))
    .unwrap()
}

#[tokio::test]
async fn blocks_side_by_side_have_their_own_keys_and_an_older_run_keeps_its_own() {
    let store = Arc::new(MemoryStore::new());
    let act = Arc::new(Act {
        contract: serde_json::from_value(json!({
            "id": "ext/act@1", "effects": ["http"],
            "input": { "type": "object" }, "output": { "type": "object" }
        }))
        .unwrap(),
        calls: AtomicU32::new(0),
        keys: Mutex::default(),
    });
    let builder = EngineBuilder::new()
        .node(Arc::clone(&act) as Arc<dyn NodeHandler>)
        .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
        .workflow(ID, workflow());
    let (engine, _) = builder.build().unwrap();
    let options = CallOptions {
        run_id: Some("new".to_owned()),
        ..CallOptions::default()
    };
    let ran = engine.call_with_options(ID, json!({}), options).await;
    assert_eq!(ran.unwrap_err().code, CODE_WORKFLOW_SUSPENDED);
    let mut keys = act.keys.lock().unwrap().clone();
    keys.sort();
    assert_eq!(keys, ["p0:c0:a", "p0:c1:b"]);

    // The same run as a BLOK before the fix left it: its plan without the mark, both blocks
    // under position 0.
    let record = store.get_run("new").await.unwrap().unwrap();
    let plan = store.get_plan(&record.plan_hash.unwrap()).await.unwrap();
    let plan = plan.unwrap();
    let before = plan.replace(r#","branchKeys":true"#, "");
    assert_ne!(before, plan);
    store.put_plan("before", ID, &before).await.unwrap();
    let old = RunRecord {
        run_id: "old".to_owned(),
        plan_hash: Some("before".to_owned()),
        status: RunStatus::Running,
        wakeup_step_key: None,
        ..store.get_run("new").await.unwrap().unwrap()
    };
    let lease = store.start_run(&old).await.unwrap();
    let fence = Fence {
        run_id: "old".to_owned(),
        generation: lease.generation,
    };
    for key in ["p0:c0:a", "p0:c0:b"] {
        store.save_step(&fence, key, &json!({})).await.unwrap();
    }
    store.release_run(&fence, "gone", 2, None).await.unwrap();

    let resumed = engine.resume_run("old").await;
    assert_eq!(resumed.unwrap_err().code, CODE_WORKFLOW_SUSPENDED);
    assert_eq!(act.calls.load(Ordering::SeqCst), 2, "a and b ran again");
}
