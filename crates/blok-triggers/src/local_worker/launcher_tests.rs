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

const TAX: &str = "from .rates import RATE\nfrom ..my_lib.money import cents\n\ndef execute(inp, ctx):\n    return {\"tax\": cents(RATE)}\n";

/// A Python handler reads a file beside it and one of a shared module (BLOK-676).
#[tokio::test(flavor = "multi_thread")]
async fn a_python_handler_imports_beside_it_and_from_a_module() {
    let dir = std::env::temp_dir().join(format!("blok-python-imports-{}", std::process::id()));
    let shop = dir.join("nodes/v1/my-shop");
    std::fs::create_dir_all(shop.join("add-tax")).unwrap();
    std::fs::create_dir_all(shop.join("my_lib")).unwrap();
    let path = shop.join("add-tax/add-tax.py");
    std::fs::write(&path, TAX).unwrap();
    std::fs::write(shop.join("add-tax/rates.py"), "RATE = 7\n").unwrap();
    let money = "def cents(n):\n    return n * 100\n";
    std::fs::write(shop.join("my_lib/money.py"), money).unwrap();
    let launch = Arc::new(LocalWorkerKind::Python3.launch());
    let pool = PersistentLocalWorker::with_pool_size(launch, 1);
    let any = || JsonSchema::object(BTreeMap::new(), vec![]);
    let contract = NodeContract::new("my-shop/add-tax@1", any(), any());
    let ctx = NodeContext::new(contract, Arc::new(NoopLogger));
    let input = json!({});
    let done = pool.execute("my-shop/add-tax@1", &path, &input, &ctx);
    assert_eq!(done.await.unwrap(), json!({ "tax": 700 }));
    std::fs::remove_dir_all(&dir).unwrap();
}
