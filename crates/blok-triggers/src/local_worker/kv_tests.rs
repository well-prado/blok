//! `ctx.kv` from real Node.js, Bun and Python workers (ADR 0050; every language: `tests/polyglot_kv.rs`): every call over the worker
//! protocol, on the host's store, and the gate on `effects`.

use super::*;
use blok_domain::JsonSchema;
use blok_engine::{KvDeliver, KvStore, NoopLogger};
use blok_store_sql::{SqlKv, SqlStore};
use serde_json::json;

struct Count;

impl KvDeliver for Count {
    fn deliver(&self, _channel: &str, _payload: Value) -> usize {
        3
    }
}

fn handler(file: &str, body: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-kv-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(file);
    std::fs::write(&path, body).unwrap();
    path
}

async fn ctx(effects: &[&str]) -> NodeContext {
    let mut contract = NodeContract::new(
        "test/kv@1",
        JsonSchema::object(BTreeMap::new(), vec![]),
        JsonSchema::object(BTreeMap::new(), vec![]),
    );
    contract.effects = effects.iter().map(|e| (*e).to_owned()).collect();
    let mut ctx = NodeContext::new(contract, Arc::new(NoopLogger));
    if !effects.is_empty() {
        let store = Arc::new(SqlStore::in_memory_sqlite().await.unwrap());
        let kv: Arc<dyn KvStore> = Arc::new(SqlKv::new(store, Some(Arc::new(Count)), 100));
        ctx.kv = Some(kv);
    }
    ctx
}

const JS: &str = r#"export default async function (input, ctx) {
  await ctx.kv.set("a", { n: 1 }, { ttlMs: 60000 });
  const a = await ctx.kv.get("a");
  await ctx.kv.del("a");
  const gone = await ctx.kv.get("a", { fresh: true });
  const one = await ctx.kv.incr("hits");
  const six = await ctx.kv.incr("hits", 5);
  const heard = await ctx.kv.publish("room", { hi: true });
  let code = null;
  await ctx.kv.set("s", "text");
  try { await ctx.kv.incr("s"); } catch (err) { code = err.code; }
  return { a, gone, one, six, heard, code };
}
"#;

const PY: &str = r#"def execute(input, ctx):
    kv = ctx["kv"]
    kv.set("a", {"n": 1}, ttl_ms=60000)
    a = kv.get("a")
    kv.delete("a")
    gone = kv.get("a", fresh=True)
    one = kv["incr"]("hits")
    six = kv.incr("hits", 5)
    heard = kv.publish("room", {"hi": True})
    kv.set("s", "text")
    code = None
    try:
        kv.incr("s")
    except Exception as err:
        code = err.code
    return {"a": a, "gone": gone, "one": one, "six": six, "heard": heard, "code": code}
"#;

async fn every_call(kind: LocalWorkerKind, file: &str, body: &str) {
    let path = handler(file, body);
    let pool = PersistentLocalWorker::with_pool_size(Arc::new(kind.launch()), 1);
    let out = pool
        .execute("test/kv@1", &path, &json!({}), &ctx(&["kv"]).await)
        .await
        .unwrap();
    assert_eq!(
        out,
        json!({"a": {"n": 1}, "gone": null, "one": 1, "six": 6, "heard": 3, "code": "kv_not_a_number"})
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_node_handler_uses_every_kv_call() {
    every_call(LocalWorkerKind::NodeJs, "every.mjs", JS).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bun_handler_uses_every_kv_call() {
    if which_bun().is_none() {
        return;
    }
    every_call(LocalWorkerKind::Bun, "every_bun.mjs", JS).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_python_handler_uses_every_kv_call() {
    every_call(LocalWorkerKind::Python3, "every.py", PY).await;
}

fn which_bun() -> Option<()> {
    std::process::Command::new("bun")
        .arg("--version")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(drop)
}

/// A node that declares no `kv` effect is refused; one that does on a host with no store is told so.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn effects_decide_who_uses_ctx_kv() {
    let path = handler(
        "gate.mjs",
        "export default async function (input, ctx) {\n  try { await ctx.kv.get(\"k\"); return { ok: true }; } catch (err) { return { code: err.code }; }\n}\n",
    );
    let pool = PersistentLocalWorker::with_pool_size(Arc::new(LocalWorkerKind::NodeJs.launch()), 1);
    let run = |ctx: NodeContext| {
        let (pool, path) = (&pool, path.clone());
        async move {
            pool.execute("test/kv@1", &path, &json!({}), &ctx)
                .await
                .unwrap()
        }
    };
    assert_eq!(
        run(ctx(&[]).await).await,
        json!({"code": "capability_denied"})
    );
    let mut storeless = ctx(&["kv.read"]).await;
    storeless.kv = None;
    assert_eq!(run(storeless).await, json!({"code": "kv_unavailable"}));
    assert_eq!(run(ctx(&["kv.read"]).await).await, json!({"ok": true}));
}
