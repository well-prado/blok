//! A send the receiver (or the app's own budget) refused is neither lost nor repeated, on the real
//! journal with `http/request@1` (BLOK-261, BLOK-262):
//!
//! - a start the host stopped before the handler ran (a spent `budgets` entry) is not a start:
//!   the retry sends, though the node's `nothingDone` does not name the budget's `rate_limited`;
//! - the retry waits what the refusal asked for (the budget's window, a 429's `Retry-After`)
//!   instead of spending the run's five attempts in half a minute.
//!
//! On SQLite, and on Postgres when `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use blok_domain::{ConnectionBudget, Workflow};
use blok_engine::{
    CallOptions, Clock, Engine, EngineBuilder, FixedClock, HttpCall, HttpClient, HttpFault,
    HttpReply, MemorySecretStore, RunEventKind, RunJournal, RunRecord, RunStatus, SqlGateway,
};
use blok_store_sql::SqlStore;
use serde_json::json;

const START_MS: u64 = 1_800_000_000_000;

/// Answers each request with the next scripted status and `Retry-After`; 200 when none is left.
struct Receiver {
    replies: Mutex<Vec<(u16, Option<&'static str>)>>,
    got: AtomicU32,
}

#[async_trait]
impl HttpClient for Receiver {
    async fn send(&self, _call: HttpCall) -> Result<HttpReply, HttpFault> {
        self.got.fetch_add(1, Ordering::SeqCst);
        let mut replies = self.replies.lock().unwrap();
        let (status, wait) = if replies.is_empty() {
            (200, None)
        } else {
            replies.remove(0)
        };
        let headers = wait.map(|w| ("retry-after".to_owned(), w.to_owned()));
        Ok(HttpReply {
            status,
            headers: headers.into_iter().collect(),
            body: Vec::new(),
        })
    }
}

/// A POST with no idempotency key, through connection `name`.
fn send(name: &str) -> Workflow {
    serde_json::from_value(json!({ "name": "Send", "version": "1.0.0", "steps": [
        { "name": "send", "node": "http/request@1", "connect": { "auth": name },
          "inputs": { "method": "POST", "url": "https://chat.test/messages", "body": { "text": "hi" } } }
    ] }))
    .unwrap()
}

struct App {
    engine: Engine,
    clock: Arc<FixedClock>,
    store: Arc<SqlStore>,
    receiver: Arc<Receiver>,
}

impl App {
    /// `budget`: how many calls connection `name` may make per hour.
    fn new(
        store: &Arc<SqlStore>,
        name: &str,
        budget: Option<u32>,
        replies: Vec<(u16, Option<&'static str>)>,
    ) -> Self {
        let clock = Arc::new(FixedClock::new(START_MS));
        let receiver = Arc::new(Receiver {
            replies: Mutex::new(replies),
            got: AtomicU32::new(0),
        });
        let mut secrets = MemorySecretStore::new();
        secrets.insert(name, BTreeMap::new());
        let budgets = budget.map(|limit| {
            let per = "1h".to_owned();
            (name.to_owned(), ConnectionBudget { limit, per })
        });
        let (engine, _) = EngineBuilder::new()
            .sql(Arc::clone(store) as Arc<dyn SqlGateway>)
            .journal(Arc::clone(store) as Arc<dyn RunJournal>)
            .secrets(Arc::new(secrets))
            .http(Arc::clone(&receiver) as Arc<dyn HttpClient>)
            .clock(Arc::clone(&clock) as Arc<dyn Clock>)
            .budgets(budgets.into_iter().collect())
            .workflow("workflows/send@1", send(name))
            .build()
            .unwrap();
        Self {
            engine,
            clock,
            store: Arc::clone(store),
            receiver,
        }
    }

    async fn start(&self, run_id: &str) {
        let opts = CallOptions {
            run_id: Some(run_id.to_owned()),
            ..CallOptions::default()
        };
        let _ = self
            .engine
            .call_with_options("workflows/send@1", json!({}), opts)
            .await;
    }

    /// Moves the clock on and lets the worker claim what is due.
    async fn after(&self, ms: u64, run_id: &str) -> RunRecord {
        self.clock.advance_ms(ms);
        self.engine.process_claimed(10).await.unwrap();
        self.store.get_run(run_id).await.unwrap().unwrap()
    }

    fn got(&self) -> u32 {
        self.receiver.got.load(Ordering::SeqCst)
    }
}

/// BLOK-261 and BLOK-262: the budget is spent when the run starts. Nothing was sent, so once the
/// budget's hour has passed the retry sends, exactly once; and the run waits for that hour.
async fn a_spent_budget_neither_loses_nor_repeats_the_send(store: &Arc<SqlStore>, tag: &str) {
    let name = format!("chat-{tag}");
    let app = App::new(store, &name, Some(1), Vec::new());
    let (first, second) = (format!("{tag}-first"), format!("{tag}-second"));
    app.start(&first).await;
    assert_eq!(app.got(), 1, "the first run spends the budget");

    app.start(&second).await;
    let run = store.get_run(&second).await.unwrap().unwrap();
    assert_eq!((run.status, app.got()), (RunStatus::Running, 1), "{run:?}");
    let wait = run.lease.next_at_ms.unwrap() - START_MS;
    assert!(
        wait > 3_000_000,
        "the retry waits for the budget, not 2 s: {wait} ms"
    );

    // The run's own backoff would have spent every attempt by now.
    for _ in 0..6 {
        let run = app.after(60_000, &second).await;
        assert_eq!((run.status, run.lease.attempt), (RunStatus::Running, 1));
    }
    let run = app.after(wait, &second).await;
    assert_eq!(
        (run.status, app.got()),
        (RunStatus::Completed, 2),
        "{run:?}"
    );

    let events = store.list_events(&second).await.unwrap();
    let kinds: Vec<_> = events.iter().map(|e| (e.generation, e.kind)).collect();
    assert!(kinds.contains(&(1, RunEventKind::NotRun)), "{kinds:?}");
    assert!(!kinds.contains(&(2, RunEventKind::NotRun)), "{kinds:?}");
}

/// BLOK-262: the receiver answers 429 and asks for two minutes. The run asks again only after
/// them, and sends once.
async fn a_429_waits_its_retry_after(store: &Arc<SqlStore>, tag: &str) {
    let app = App::new(store, "chat", None, vec![(429, Some("120"))]);
    let run_id = format!("{tag}-busy");
    app.start(&run_id).await;
    for _ in 0..5 {
        let run = app.after(20_000, &run_id).await;
        assert_eq!((run.status, app.got()), (RunStatus::Running, 1), "{run:?}");
    }
    let run = app.after(21_000, &run_id).await;
    assert_eq!(
        (run.status, app.got(), run.lease.attempt),
        (RunStatus::Completed, 2, 2),
        "{run:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_send_is_neither_lost_nor_repeated() {
    let sqlite = Arc::new(SqlStore::connect("sqlite::memory:").await.unwrap());
    a_spent_budget_neither_loses_nor_repeats_the_send(&sqlite, "lite").await;
    a_429_waits_its_retry_after(&sqlite, "lite").await;
    if let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") {
        let postgres = Arc::new(SqlStore::connect(&url).await.unwrap());
        let tag = format!("pg{}", std::process::id());
        a_spent_budget_neither_loses_nor_repeats_the_send(&postgres, &tag).await;
        a_429_waits_its_retry_after(&postgres, &tag).await;
    }
}
