use super::pool::pool_size_for;
use super::*;
use blok_domain::JsonSchema;
use blok_engine::{NoopLogger, SqlGateway, SqlResult, SqlStatement};
use serde_json::json;
use std::collections::BTreeSet;
use std::time::Duration;

/// A host that answers `ctx.sql` only once every request it expects is waiting on it.
struct AllAtOnce(tokio::sync::Barrier);

#[async_trait]
impl SqlGateway for AllAtOnce {
    async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        self.0.wait().await;
        Ok(vec![SqlResult::default(); statements.len()])
    }

    async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        self.run(statements).await
    }
}

/// A database that takes its time.
struct Slow(Duration);

#[async_trait]
impl SqlGateway for Slow {
    async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        tokio::time::sleep(self.0).await;
        Ok(vec![SqlResult::default(); statements.len()])
    }

    async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        self.run(statements).await
    }
}

fn script(label: &str, file: &str, body: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("blok-pool-{label}-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(file);
    std::fs::write(&path, body).unwrap();
    path
}

fn ctx_with(host: Option<Arc<dyn SqlGateway>>) -> NodeContext {
    let contract = NodeContract::new(
        "test/pool@1",
        JsonSchema::object(BTreeMap::new(), vec![]),
        JsonSchema::object(BTreeMap::new(), vec![]),
    );
    let mut ctx = NodeContext::new(contract, Arc::new(NoopLogger));
    ctx.sql = host;
    ctx
}

async fn call(
    pool: &PersistentLocalWorker,
    path: &Path,
    input: Value,
    ctx: &NodeContext,
) -> Result<Value, BlokError> {
    pool.execute("test/pool@1", path, &input, ctx).await
}

async fn pids_of_eight_waiting_at_once(launch: WorkerLaunch, path: &Path, pool: usize) -> usize {
    let pool = Arc::new(PersistentLocalWorker::with_pool_size(
        Arc::new(launch),
        pool,
    ));
    let host: Arc<dyn SqlGateway> = Arc::new(AllAtOnce(tokio::sync::Barrier::new(8)));
    let mut calls = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let (pool, path, ctx) = (
            Arc::clone(&pool),
            path.to_owned(),
            ctx_with(Some(Arc::clone(&host))),
        );
        calls.spawn(async move {
            let out = pool.execute("test/pool@1", &path, &json!({}), &ctx).await;
            out.unwrap()["pid"].as_u64().unwrap()
        });
    }
    let pids = tokio::time::timeout(Duration::from_secs(20), async {
        let mut pids = BTreeSet::new();
        while let Some(pid) = calls.join_next().await {
            pids.insert(pid.unwrap());
        }
        pids
    })
    .await
    .expect("eight requests never waited on the host at once");
    pids.len()
}

/// A one-at-a-time worker holds its process while it waits on the host, so on one CPU the pool
/// must still let eight requests wait on the database at once (two per CPU never would).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_cpu_serves_eight_requests_waiting_on_the_host_at_once() {
    let path = script(
        "wait",
        "wait.py",
        "import os\ndef execute(inp, ctx):\n    ctx['sql']('SELECT 1', [])\n    return {'pid': os.getpid()}\n",
    );
    let launch = LocalWorkerKind::Python3.launch();
    let processes = pids_of_eight_waiting_at_once(launch, &path, pool_size_for(1)).await;
    assert_eq!(
        processes, 8,
        "one Python worker per request waiting on the host"
    );
}

/// A concurrent worker (ADR 0025) takes all eight on one process: the pool of one never grows.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn one_concurrent_worker_serves_eight_requests_waiting_on_the_host() {
    let path = script(
        "many",
        "wait.mjs",
        "export default async function (input, ctx) {\n  await ctx.sql('SELECT 1');\n  return { pid: process.pid };\n}\n",
    );
    let processes = pids_of_eight_waiting_at_once(LocalWorkerKind::NodeJs.launch(), &path, 1).await;
    assert_eq!(processes, 1, "eight requests on one Node.js worker");
}

/// A request dropped while the host runs its `ctx.sql` (a client gone, a timeout) has that call
/// refused, so its handler finishes and the worker goes on serving, past the stuck-worker grace.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_request_leaves_its_worker_serving() {
    let path = script(
        "cancel",
        "cancel.mjs",
        "export default async function (input, ctx) {\n  if (input.sql) await ctx.sql('SELECT 1');\n  return { pid: process.pid };\n}\n",
    );
    let pool = PersistentLocalWorker::with_pool_size(Arc::new(LocalWorkerKind::NodeJs.launch()), 1);
    let ctx = ctx_with(Some(Arc::new(Slow(Duration::from_millis(400)))));
    let run = |sql: bool| call(&pool, &path, json!({ "sql": sql }), &ctx);
    let first = run(false).await.unwrap()["pid"].clone();
    let cancelled = tokio::time::timeout(Duration::from_millis(100), run(true)).await;
    assert!(cancelled.is_err(), "the slow call is cut by the timeout");
    assert_eq!(run(false).await.unwrap()["pid"], first);
    tokio::time::sleep(Duration::from_millis(2_500)).await;
    assert_eq!(
        run(false).await.unwrap()["pid"],
        first,
        "the worker answered its cancelled request, so it was never killed"
    );
}

/// A worker that never answers a cancelled request is killed after the grace, and replaced.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_worker_stuck_on_a_cancelled_request_is_replaced() {
    let path = script(
        "stuck",
        "stuck.py",
        "import os, time\ndef execute(inp, ctx):\n    time.sleep(inp.get('sleep', 0))\n    return {'pid': os.getpid()}\n",
    );
    let pool =
        PersistentLocalWorker::with_pool_size(Arc::new(LocalWorkerKind::Python3.launch()), 1);
    let ctx = ctx_with(None);
    let run = |sleep: u64| call(&pool, &path, json!({ "sleep": sleep }), &ctx);
    let first = run(0).await.unwrap()["pid"].clone();
    let stuck = tokio::time::timeout(Duration::from_millis(100), run(60)).await;
    assert!(stuck.is_err());
    let next = tokio::time::timeout(Duration::from_secs(10), run(0))
        .await
        .expect("the stuck worker was never replaced")
        .unwrap();
    assert_ne!(next["pid"], first, "a fresh worker took over");
}

#[tokio::test]
async fn pool_reuses_one_worker_sequentially_and_scales_on_parallel_burst() {
    let path = script(
        "burst",
        "pid.py",
        "import os, time\ndef execute(inp, ctx):\n    if inp.get('meet'):\n        os.makedirs(inp['meet'], exist_ok=True)\n        open(os.path.join(inp['meet'], str(os.getpid())), 'w').close()\n        end = time.time() + 20\n        while len(os.listdir(inp['meet'])) < 2 and time.time() < end:\n            time.sleep(0.01)\n    return {'pid': os.getpid()}\n",
    );
    let worker =
        PersistentLocalWorker::with_pool_size(Arc::new(LocalWorkerKind::Python3.launch()), 2);
    let ctx = ctx_with(None);

    // Sequential calls reuse the same worker process.
    let a = worker
        .execute("test/pool@1", &path, &json!({}), &ctx)
        .await
        .unwrap();
    let b = worker
        .execute("test/pool@1", &path, &json!({}), &ctx)
        .await
        .unwrap();
    assert_eq!(a["pid"], b["pid"]);

    // Two calls at once fan out across both processes: each waits for the other to start, however
    // slow the machine is (BLOK-550).
    let meet = path.with_file_name("meet");
    let _ = std::fs::remove_dir_all(&meet);
    let both = json!({ "meet": meet });
    let (r1, r2) = tokio::join!(
        worker.execute("test/pool@1", &path, &both, &ctx),
        worker.execute("test/pool@1", &path, &both, &ctx),
    );
    assert_ne!(r1.unwrap()["pid"], r2.unwrap()["pid"]);
}

/// Node's readline ends a line at U+2028 and U+2029 too, which JSON leaves raw in a string (CORE-45).
#[tokio::test]
async fn a_string_holding_unicode_line_separators_reaches_a_node_handler_whole() {
    let path = script(
        "seps",
        "echo.mjs",
        "export default async function (input) {\n  return { text: input.text };\n}\n",
    );
    let worker =
        PersistentLocalWorker::with_pool_size(Arc::new(LocalWorkerKind::NodeJs.launch()), 1);
    let text = "utm\u{2028}one\u{2029}two";
    let out = call(&worker, &path, json!({ "text": text }), &ctx_with(None)).await;
    assert_eq!(out.unwrap()["text"], text);
}

/// BLOK-262: the wait a handler puts on the error it throws (a 429's Retry-After) reaches the
/// host with a retryable error, in JavaScript and in Python; any other value is left out.
#[tokio::test]
async fn a_handler_s_retry_after_reaches_the_host() {
    let js = script(
        "wait",
        "busy.mjs",
        "export default async function (input) {\n  throw Object.assign(new Error('busy'), { code: input.code, retryAfterMs: input.wait });\n}\n",
    );
    let py = script(
        "wait",
        "busy.py",
        "def execute(input, ctx):\n    err = Exception('busy')\n    err.code = input['code']\n    err.retry_after_ms = input['wait']\n    raise err\n",
    );
    let mut ctx = ctx_with(None);
    let mut contract = (*ctx.contract).clone();
    contract.errors = vec!["rate_limited".to_owned(), "refused".to_owned()];
    contract.retryable = vec!["rate_limited".to_owned()];
    ctx.contract = Arc::new(contract);
    for (kind, path) in [
        (LocalWorkerKind::NodeJs, &js),
        (LocalWorkerKind::Python3, &py),
    ] {
        let worker = PersistentLocalWorker::with_pool_size(Arc::new(kind.launch()), 1);
        for (code, wait, expected) in [
            ("rate_limited", json!(30_000), Some(30_000)),
            ("rate_limited", json!(1500.2), Some(1_501)),
            ("rate_limited", json!("soon"), None),
            ("rate_limited", json!(-5), None),
            ("refused", json!(30_000), None),
        ] {
            let input = json!({ "code": code, "wait": wait });
            let err = call(&worker, path, input, &ctx).await.unwrap_err();
            assert_eq!(
                (err.code.as_str(), err.retry_after_ms()),
                (code, expected),
                "{path:?} {wait}"
            );
        }
    }
}

/// BLOK-394: what a handler puts in `err.details` reaches the host, in JavaScript and in Python;
/// a value that is not an object, or that JSON cannot hold, is left out and the error stays.
#[tokio::test]
async fn a_handler_s_error_details_reach_the_host() {
    let js = script(
        "details",
        "said.mjs",
        "export default async function ({ said }) {\n  if (said === 'loop') { said = {}; said.self = said; }\n  if (said === 'huge') said = { text: 'x'.repeat(70000) };\n  throw Object.assign(new Error('no'), { code: 'refused', details: said });\n}\n",
    );
    let py = script(
        "details",
        "said.py",
        "def execute(input, ctx):\n    said = input['said']\n    if said == 'loop':\n        said = {}\n        said['self'] = said\n    if said == 'huge':\n        said = {'text': 'x' * 70000}\n    err = Exception('no')\n    err.code = 'refused'\n    err.details = said\n    raise err\n",
    );
    let mut ctx = ctx_with(None);
    let mut contract = (*ctx.contract).clone();
    contract.errors = vec!["refused".to_owned()];
    ctx.contract = Arc::new(contract);
    let said = json!({ "status": 403, "reason": "TopicDisallowed" });
    for (kind, path) in [
        (LocalWorkerKind::NodeJs, &js),
        (LocalWorkerKind::Python3, &py),
    ] {
        let worker = PersistentLocalWorker::with_pool_size(Arc::new(kind.launch()), 1);
        for (given, expected) in [
            (said.clone(), Some(said.clone())),
            (
                json!({ "status": 429, "retryAfterMs": 5 }),
                Some(json!({ "status": 429 })),
            ),
            (json!("text"), None),
            (json!([1]), None),
            (json!(null), None),
            (json!("loop"), None),
            (json!("huge"), None),
        ] {
            let input = json!({ "said": given });
            let err = call(&worker, path, input, &ctx).await.unwrap_err();
            assert_eq!(err.code, "refused", "{path:?} {given}");
            let details = err.extra.and_then(|extra| extra.details);
            assert_eq!(details, expected, "{path:?} {given}");
        }
    }
}

#[test]
fn a_worker_never_inherits_the_servers_secrets() {
    let launch = WorkerLaunch::new("runtime.nodejs", "node", ["worker.mjs"]);
    let cmd = launch.command();
    let removed: BTreeSet<String> = cmd
        .as_std()
        .get_envs()
        .filter(|(_, value)| value.is_none())
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .collect();
    for name in SERVER_SECRETS {
        assert!(removed.contains(name), "{name} reaches the worker");
    }
}

/// A database that cannot take a call now (BLOK-170): no connection came free in time.
struct Busy;

#[async_trait]
impl SqlGateway for Busy {
    async fn run(&self, _: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        let err = BlokError::new(
            "store_sql_error",
            "SQL store operation \"acquire\" failed: pool timed out while waiting for an open connection",
            "store.sql",
            blok_domain::ErrorCategory::Dependency,
        );
        Err(err)
    }

    async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        self.run(statements).await
    }
}

/// A `ctx.sql` call the database could not take now fails the handler with `sql_busy`, which the
/// host lets through as a retryable error although the contract does not declare it, so a durable
/// run retries the step instead of failing it for good. A refused statement stays `sql_error`.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_busy_database_fails_the_step_retryably_with_sql_busy() {
    let path = script(
        "busy",
        "busy.mjs",
        "export default async function (input, ctx) {\n  await ctx.sql('SELECT 1');\n  return {};\n}\n",
    );
    let pool = PersistentLocalWorker::with_pool_size(Arc::new(LocalWorkerKind::NodeJs.launch()), 1);
    let busy = call(&pool, &path, json!({}), &ctx_with(Some(Arc::new(Busy))))
        .await
        .unwrap_err();
    assert_eq!(busy.code, "sql_busy");
    assert!(busy.retryable, "{busy:?}");
    assert!(busy.message.contains("pool timed out"), "{busy:?}");
}

/// A machine with no locale (a container, a service) gets a UTF-8 one, in the variable that wins;
/// one that already speaks UTF-8 keeps its own (BLOK-654).
#[test]
fn a_worker_gets_a_utf8_locale_when_the_machine_names_none() {
    let of = |env: &[(&str, &str)]| {
        super::locale_to_set(|name| {
            let found = env.iter().find(|(key, _)| *key == name);
            found.map(|(_, value)| (*value).to_owned())
        })
    };
    assert_eq!(of(&[]), Some("LC_CTYPE"));
    assert_eq!(of(&[("LANG", "C"), ("LC_ALL", "")]), Some("LC_CTYPE"));
    assert_eq!(of(&[("LANG", "pt_BR.UTF-8")]), None);
    assert_eq!(of(&[("LC_CTYPE", "C.utf8"), ("LANG", "C")]), None);
    assert_eq!(
        of(&[("LC_CTYPE", "C"), ("LANG", "C.UTF-8")]),
        Some("LC_CTYPE")
    );
    assert_eq!(
        of(&[("LC_ALL", "POSIX"), ("LANG", "C.UTF-8")]),
        Some("LC_ALL")
    );
}
