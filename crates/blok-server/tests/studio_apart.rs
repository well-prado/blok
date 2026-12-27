//! What the app does with the asks of a Studio in another process (BLOK-453), when processes die,
//! come late or meet. On SQLite, and on Postgres when `BLOK_TEST_POSTGRES_URL` is set.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use blok_domain::Workflow;
use blok_engine::studio_access::{ActSearch, StudioAccess, StudioAct, random_hex};
use blok_engine::studio_asks::{
    ASK_LEASE_MS, ASK_TRIES, AppHere, AskState, StudioAnswer, StudioAsk, StudioAsks,
};
use blok_engine::{Clock, EngineBuilder, RunJournal, SqlGateway, TraceStore};
use blok_server::studio_api::apart::AskDesk;
use blok_server::{BlokServerBuilder, ServerConfig};
use blok_store_sql::{JournalSeal, ScratchDatabase, SqlStore};
use serde_json::{Value, json};

const START: u64 = 1_800_000_000_000;

#[derive(Debug, Clone)]
struct Hand(Arc<AtomicU64>);

impl Clock for Hand {
    fn now_ms(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

struct App {
    desk: Arc<AskDesk>,
    store: Arc<SqlStore>,
    clock: Hand,
    scratch: Option<ScratchDatabase>,
}

fn process(name: &str) -> AppHere {
    AppHere {
        instance: name.to_owned(),
        workers: true,
        until_ms: START + 90_000,
    }
}

impl App {
    async fn each() -> Vec<Self> {
        let mut apps = vec![Self::on(SqlStore::in_memory_sqlite().await.unwrap(), None).await];
        if let Ok(url) = std::env::var("BLOK_TEST_POSTGRES_URL") {
            let name = format!("asks_{}", &random_hex().unwrap()[..12]);
            let scratch = ScratchDatabase::create(&url, &name).await.unwrap();
            let store = SqlStore::connect(scratch.url()).await.unwrap();
            apps.push(Self::on(store, Some(scratch)).await);
        }
        apps
    }

    async fn on(store: SqlStore, scratch: Option<ScratchDatabase>) -> Self {
        let seal = JournalSeal::new("MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=", []);
        let store = Arc::new(store.with_journal_seal(Some(seal.unwrap())).await.unwrap());
        let clock = Hand(Arc::new(AtomicU64::new(START)));
        let wf = json!({ "name": "pay", "trigger": { "queue": { "name": "pay" } }, "steps": [{ "name": "note", "node": "counter/incr@1",
            "inputs": { "key": "paid" } }] });
        let wf: Workflow = serde_json::from_value(wf).unwrap();
        let (engine, shapes) = EngineBuilder::new()
            .sql(Arc::clone(&store) as Arc<dyn SqlGateway>)
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .pauses(Arc::clone(&store) as _)
            .workflow("workflows/pay@1", wf.clone())
            .build()
            .unwrap();
        let workflows = vec![("workflows/pay@1".to_owned(), wf)];
        let server = BlokServerBuilder::new(Arc::new(engine), workflows, shapes)
            .journal(Arc::clone(&store) as Arc<dyn RunJournal>)
            .trace_store(Arc::clone(&store) as Arc<dyn TraceStore>)
            .metadata_store(Arc::clone(&store) as _)
            .studio_asks(Arc::clone(&store) as _, Arc::clone(&store) as _)
            .clock(Arc::new(clock.clone()))
            .config(ServerConfig {
                enable_studio: false,
                enforce_runtime_readiness: false,
                ..ServerConfig::default()
            })
            .build()
            .unwrap();
        Self {
            desk: Arc::clone(server.ask_desk().unwrap()),
            store,
            clock,
            scratch,
        }
    }

    /// Ana asks it, as Studio writes it down.
    async fn asked(&self, method: &str, uri: &str, body: &Value, again: bool) -> String {
        let id = random_hex().unwrap();
        let act = StudioAct {
            id: id.clone(),
            at_ms: self.clock.now_ms(),
            who: "Ana".to_owned(),
            key_id: None,
            action: format!("{method} {uri}"),
            target: uri.to_owned(),
            status: None,
        };
        self.store.begin_act(&act).await.unwrap();
        let ask = StudioAsk {
            id: id.clone(),
            at_ms: act.at_ms,
            until_ms: act.at_ms + 60_000,
            who: act.who,
            method: method.to_owned(),
            uri: uri.to_owned(),
            idempotency_key: None,
            body: body.to_string(),
            again,
            for_app: None,
            tries: 0,
        };
        self.store.add_ask(&ask).await.unwrap();
        id
    }

    /// A pause: what it did is easy to see in the database.
    async fn pause(&self, again: bool) -> String {
        let uri = "/__blok/api/v1/pauses/workflows/pay@1";
        self.asked("PUT", uri, &json!({ "reason": "lunch-4711" }), again)
            .await
    }

    async fn paused(&self) -> bool {
        let sql = "SELECT COUNT(*) AS n FROM blok_studio_metadata";
        self.count(sql).await > 0
    }

    async fn count(&self, sql: &str) -> i64 {
        let statement = blok_engine::SqlStatement {
            sql: sql.to_owned(),
            params: Vec::new(),
            expect: None,
        };
        let done = self.store.run(&[statement]).await.unwrap();
        done[0].rows[0]["n"].as_i64().unwrap()
    }

    async fn ended(&self, id: &str) -> Option<u16> {
        let search = ActSearch {
            limit: 50,
            ..ActSearch::default()
        };
        let acts = self.store.acts(&search).await.unwrap();
        acts.into_iter().find(|act| act.id == id).unwrap().status
    }

    async fn answer(&self, id: &str) -> StudioAnswer {
        match self.store.ask_state(id).await.unwrap() {
            AskState::Answered(answer) => answer,
            other => panic!("no answer: {other:?}"),
        }
    }

    fn passes(&self, ms: u64) {
        self.clock.0.fetch_add(ms, Ordering::SeqCst);
    }

    async fn done(self) {
        drop(self.desk);
        SqlStore::clone(&self.store).close().await;
        if let Some(scratch) = self.scratch {
            scratch.drop_database().await.unwrap();
        }
    }
}

#[tokio::test]
async fn an_ask_is_done_once_as_who_asked_and_its_text_is_sealed() {
    for app in App::each().await {
        let id = app.pause(true).await;
        let clear = "SELECT COUNT(*) AS n FROM blok_studio_asks WHERE body LIKE '%lunch-4711%'";
        assert_eq!(app.count(clear).await, 0);
        let (a, b) = (process("a"), process("b"));
        let (one, two) = tokio::join!(app.desk.take(&a), app.desk.take(&b));
        let mut taken: Vec<_> = [("a", one), ("b", two)]
            .into_iter()
            .filter_map(|(who, ask)| Some((who, ask.unwrap()?)))
            .collect();
        assert_eq!(taken.len(), 1, "one process takes it");
        let (who, ask) = taken.remove(0);
        assert!(!app.store.take_back_ask(&id).await.unwrap(), "it is taken");
        app.desk.answer(who, ask).await.unwrap();
        let answer = app.answer(&id).await;
        assert_eq!(answer.status, 200, "{}", answer.body);
        assert!(app.paused().await);
        let said: Value = serde_json::from_str(&answer.body).unwrap();
        assert_eq!(
            (&said["by"], &said["reason"]),
            (&json!("Ana"), &json!("lunch-4711"))
        );
        assert_eq!(app.ended(&id).await, Some(200));
        app.store.forget_ask(&id).await.unwrap();
        assert_eq!(app.store.ask_state(&id).await.unwrap(), AskState::Gone);
        app.done().await;
    }
}

#[tokio::test]
async fn an_ask_whose_app_died_is_done_again_only_when_twice_is_as_good_as_once() {
    for app in App::each().await {
        let (dead, alive) = (process("dead"), process("alive"));
        let twice = app.pause(true).await;
        let first = app.desk.take(&dead).await.unwrap().unwrap();
        app.passes(ASK_LEASE_MS - 1);
        assert_eq!(
            app.desk.take(&alive).await.unwrap(),
            None,
            "it may be at it"
        );
        app.passes(1);
        let second = app.desk.take(&alive).await.unwrap().unwrap();
        assert_eq!((second.id.as_str(), second.tries), (twice.as_str(), 2));
        app.desk.answer("alive", second).await.unwrap();
        assert_eq!(app.answer(&twice).await.status, 200);
        // The dead one was only slow: the answer is no longer its to give.
        app.desk.answer("dead", first).await.unwrap();
        assert_eq!(app.ended(&twice).await, Some(200));

        app.store.forget_ask(&twice).await.unwrap();
        let once = app.pause(false).await;
        app.desk.take(&dead).await.unwrap().unwrap();
        app.passes(ASK_LEASE_MS);
        let second = app.desk.take(&alive).await.unwrap().unwrap();
        app.desk.answer("alive", second).await.unwrap();
        let answer = app.answer(&once).await;
        assert_eq!(answer.status, 502);
        assert!(answer.body.contains("outcome_unknown"), "{}", answer.body);
        assert_eq!(app.ended(&once).await, Some(502));
        app.done().await;
    }
}

#[tokio::test]
async fn an_ask_that_kills_each_app_or_comes_late_ends() {
    for app in App::each().await {
        let dead = process("dead");
        let kills = app.pause(true).await;
        for _ in 0..ASK_TRIES {
            assert!(app.desk.take(&dead).await.unwrap().is_some());
            app.passes(ASK_LEASE_MS);
        }
        let last = app.desk.take(&dead).await.unwrap().unwrap();
        app.desk.answer("dead", last).await.unwrap();
        assert_eq!(app.answer(&kills).await.status, 502);
        assert!(!app.paused().await, "it was done once more");
        app.store.forget_ask(&kills).await.unwrap();

        // Nobody was there for a minute: a click does not act later on.
        let late = app.pause(true).await;
        app.passes(60_000);
        assert_eq!(app.desk.take(&dead).await.unwrap(), None);
        assert_eq!(app.store.ask_state(&late).await.unwrap(), AskState::Gone);
        assert_eq!(app.ended(&late).await, Some(504));
        assert!(!app.paused().await);
        app.done().await;
    }
}

#[tokio::test]
async fn the_app_does_only_what_studio_may_ask_and_only_with_workers() {
    for app in App::each().await {
        let uri = "/__blok/api/v1/runs/export";
        let id = app.asked("GET", uri, &json!({}), true).await;
        let idle = AppHere {
            workers: false,
            ..process("idle")
        };
        assert_eq!(app.desk.take(&idle).await.unwrap(), None);
        let ask = app.desk.take(&process("a")).await.unwrap().unwrap();
        app.desk.answer("a", ask).await.unwrap();
        assert_eq!(app.answer(&id).await.status, 403);

        let back = app.pause(true).await;
        assert!(app.store.take_back_ask(&back).await.unwrap());
        assert_eq!(app.desk.take(&process("a")).await.unwrap(), None);
        for here in [process("a"), idle] {
            app.store.app_is_here(&here).await.unwrap();
        }
        app.store.app_is_here(&process("a")).await.unwrap();
        assert_eq!(app.store.apps(START).await.unwrap().len(), 2);
        assert_eq!(app.store.apps(START + 90_000).await.unwrap(), []);
        app.store.app_left("a").await.unwrap();
        assert_eq!(app.store.apps(START).await.unwrap().len(), 1);
        app.done().await;
    }
}
