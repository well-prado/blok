//! A worker outlives the runtime thread that asked for it (BLOK-391).

use std::time::Duration;

use blok_domain::JsonSchema;
use blok_engine::NoopLogger;
use serde_json::json;

use super::*;

const PY: &str = "import os\ndef execute(inp, ctx):\n    return {\"pid\": os.getpid()}\n";

/// `block_in_place` turns the thread it runs on into a blocking one, which ends once idle: with
/// one thread in the runtime, that is the thread the worker was asked for on.
#[test]
fn a_worker_outlives_the_runtime_thread_that_asked_for_it() {
    let dir = std::env::temp_dir().join(format!("blok-launcher-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("pid.py");
    std::fs::write(&path, PY).unwrap();
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .thread_keep_alive(Duration::from_millis(20))
        .enable_all()
        .build()
        .unwrap();
    let (before, after) = runtime.block_on(async move {
        let launch = Arc::new(LocalWorkerKind::Python3.launch());
        let pool = PersistentLocalWorker::with_pool_size(launch, 1);
        let contract = NodeContract::new(
            "test/pid@1",
            JsonSchema::object(BTreeMap::new(), vec![]),
            JsonSchema::object(BTreeMap::new(), vec![]),
        );
        let ctx = NodeContext::new(contract, Arc::new(NoopLogger));
        let input = json!({});
        let before = pool
            .execute("test/pid@1", &path, &input, &ctx)
            .await
            .unwrap();
        tokio::spawn(async {
            tokio::task::block_in_place(|| std::thread::sleep(Duration::from_millis(50)));
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(500)).await;
        let after = pool
            .execute("test/pid@1", &path, &input, &ctx)
            .await
            .unwrap();
        (before, after)
    });
    assert_eq!(before, after, "the worker was killed and replaced");
}
