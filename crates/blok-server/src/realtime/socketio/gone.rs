//! What a namespace's `disconnect` node hears (BLOK-373): that a client left, whoever ended the
//! connection, the end of its server included.
//!
//! Each connection of such a namespace is a row of `blok_sockets`, held by the process that serves
//! it, and each process keeps a row of `blok_socket_hosts` fresh. A row is closed first, then the
//! node is asked, then the row goes: so a process that dies anywhere leaves one behind, and the
//! others find it once the dead one's own row is old. The node may hear twice of one client.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use blok_domain::BlokError;
use blok_engine::{Engine, SqlGateway, SqlStatement};
use futures::StreamExt as _;
use serde_json::{Map, Value, json};
use sha2::{Digest as _, Sha256};

use super::{ConnectNode, SocketIo, SocketIoConfig};
use crate::realtime::now_ms;

/// How often a process says it is there and looks for the clients of one that is not.
const EVERY: Duration = Duration::from_secs(10);
/// How long after its last word a process counts as gone.
const HOST_LASTS_MS: i64 = 30_000;
/// How long after a node that failed it is asked again, and how many times in all.
const AGAIN_AFTER_MS: i64 = 30_000;
const MAX_TRIES: i64 = 5;
/// Rows looked at in one go, and nodes asked at a time.
const PAGE: usize = 100;
const AT_A_TIME: usize = 16;

const HOST_IS_HERE: &str = "INSERT INTO blok_socket_hosts (id, until_ms) VALUES ($1, $2)
    ON CONFLICT (id) DO UPDATE SET until_ms = excluded.until_ms";
const OPEN: &str =
    "INSERT INTO blok_sockets (id, host, namespace, session_key, session_json, opened_at_ms)
    VALUES ($1, $2, $3, $4, $5, $6)";
const CLOSE: &str = "UPDATE blok_sockets SET closed_at_ms = $1, attempts = attempts + 1
    WHERE id = $2 AND host = $3 AND closed_at_ms IS NULL";
/// The rows of a process that is gone, and the ones whose node failed here a while ago.
const LEFT_BEHIND: &str = "SELECT s.id, s.host, s.namespace, s.session_json, s.attempts
    FROM blok_sockets s LEFT JOIN blok_socket_hosts h ON h.id = s.host
    WHERE (s.host <> $1 AND (h.until_ms IS NULL OR h.until_ms < $2))
        OR (s.host = $3 AND s.closed_at_ms < $4)
    ORDER BY s.id LIMIT 100";
const TAKE: &str = "UPDATE blok_sockets SET host = $1, closed_at_ms = $2, attempts = attempts + 1
    WHERE id = $3 AND host = $4 AND attempts = $5";
const OTHERS: &str = "SELECT COUNT(*) AS others
    FROM blok_sockets s JOIN blok_socket_hosts h ON h.id = s.host
    WHERE s.namespace = $1 AND s.session_key = $2 AND s.closed_at_ms IS NULL AND h.until_ms >= $3";
const FORGET: &str = "DELETE FROM blok_sockets WHERE id = $1";
const FORGET_HOSTS: &str = "DELETE FROM blok_socket_hosts
    WHERE until_ms < $1 AND id NOT IN (SELECT host FROM blok_sockets)";
const DAY_MS: i64 = 86_400_000;

/// The connections of the namespaces that have a `disconnect` node.
pub(super) struct Leaving {
    engine: Arc<Engine>,
    db: Arc<dyn SqlGateway>,
    nodes: BTreeMap<String, ConnectNode>,
    /// When this process last said it is there.
    here_at: AtomicI64,
}

/// A client that left.
struct Gone {
    id: String,
    namespace: String,
    session: Value,
    attempts: i64,
}

fn statement(sql: &str, params: Vec<Value>) -> SqlStatement {
    SqlStatement {
        sql: sql.to_owned(),
        params,
        expect: None,
    }
}

/// What two connections of one session share, whatever its length.
fn session_key(session: &Value) -> String {
    let digest = Sha256::digest(session.to_string().as_bytes());
    digest.iter().take(16).fold(String::new(), |mut key, byte| {
        use std::fmt::Write as _;
        let _ = write!(key, "{byte:02x}");
        key
    })
}

impl Leaving {
    /// None when no namespace asks, or the app has no database.
    pub(super) fn of(config: &SocketIoConfig, engine: &Arc<Engine>) -> Option<Self> {
        let named = |(name, space): (&String, &super::SocketNamespace)| {
            Some((name.clone(), space.disconnect.clone()?))
        };
        let nodes: BTreeMap<_, _> = config.namespaces.iter().filter_map(named).collect();
        if nodes.is_empty() {
            return None;
        }
        Some(Self {
            engine: Arc::clone(engine),
            db: Arc::clone(engine.database()?),
            nodes,
            here_at: AtomicI64::new(0),
        })
    }

    /// Writes down a client let into `namespace`, by the id [`Self::left`] takes; none when the
    /// namespace has no `disconnect`.
    pub(super) async fn opened(
        &self,
        id: &str,
        namespace: &str,
        session: &Value,
    ) -> Result<Option<String>, BlokError> {
        if !self.nodes.contains_key(namespace) {
            return Ok(None);
        }
        let now = now_ms();
        if now - self.here_at.load(Ordering::Acquire) > HOST_LASTS_MS / 2 {
            self.say_here().await?;
        }
        let host = self.engine.worker();
        let id = format!("{host}:{id}");
        let (key, text) = (session_key(session), session.to_string());
        let row = vec![
            json!(id),
            json!(host),
            json!(namespace),
            json!(key),
            json!(text),
            json!(now),
        ];
        self.db.run(&[statement(OPEN, row)]).await?;
        Ok(Some(id))
    }

    /// Tells the node that the client of row `id` left, unless another process already took it.
    pub(super) async fn left(&self, id: String, namespace: String, session: Value) {
        let row = vec![json!(now_ms()), json!(id), json!(self.engine.worker())];
        match self.db.run(&[statement(CLOSE, row)]).await {
            Ok(done) if done.first().is_some_and(|r| r.rows_affected == 0) => {}
            Ok(_) => {
                let gone = Gone {
                    id,
                    namespace,
                    session,
                    attempts: 1,
                };
                self.tell(gone).await;
            }
            // The row stays open here: it is found once this process is gone.
            Err(err) => self.log(&namespace, err.code.as_str()),
        }
    }

    async fn say_here(&self) -> Result<(), BlokError> {
        let now = now_ms();
        let row = vec![json!(self.engine.worker()), json!(now + HOST_LASTS_MS)];
        self.db.run(&[statement(HOST_IS_HERE, row)]).await?;
        self.here_at.store(now, Ordering::Release);
        Ok(())
    }

    /// Asks the node, and forgets the client once it answered, refused or failed too often.
    async fn tell(&self, gone: Gone) {
        let Gone {
            id,
            namespace,
            session,
            attempts,
        } = gone;
        let done = match self.nodes.get(&namespace) {
            Some(node) => self.ask(node, &namespace, session).await,
            // The namespace no longer asks.
            None => Ok(()),
        };
        if let Err(err) = done {
            self.log(&namespace, err.code.as_str());
            if attempts < MAX_TRIES && !crate::realtime::access::refuses(&err) {
                return;
            }
        }
        let forgot = self.db.run(&[statement(FORGET, vec![json!(id)])]).await;
        if let Err(err) = forgot {
            self.log(&namespace, err.code.as_str());
        }
    }

    async fn ask(
        &self,
        node: &ConnectNode,
        namespace: &str,
        session: Value,
    ) -> Result<(), BlokError> {
        let same = vec![
            json!(namespace),
            json!(session_key(&session)),
            json!(now_ms()),
        ];
        let counted = self.db.run(&[statement(OTHERS, same)]).await?;
        let row = counted.first().and_then(|r| r.rows.first());
        let others = row.and_then(|r| r.get("others")).and_then(Value::as_i64);
        let input =
            json!({ "namespace": namespace, "session": session, "others": others.unwrap_or(0) });
        self.engine
            .call_guard_with(node.id(), input, &node.connections())
            .await
            .map(|_| ())
    }

    /// Says this process is there, and hears of the clients others left behind.
    pub(super) async fn look(&self) -> Result<(), BlokError> {
        self.say_here().await?;
        loop {
            let now = now_ms();
            let host = self.engine.worker();
            let of = vec![
                json!(host),
                json!(now),
                json!(host),
                json!(now - AGAIN_AFTER_MS),
            ];
            let mut found = self.db.run(&[statement(LEFT_BEHIND, of)]).await?;
            let rows = found.pop().map(|r| r.rows).unwrap_or_default();
            let last = rows.len() < PAGE;
            futures::stream::iter(rows)
                .for_each_concurrent(AT_A_TIME, |row| self.take(row, now))
                .await;
            if last {
                break;
            }
        }
        let old = vec![json!(now_ms() - DAY_MS)];
        self.db.run(&[statement(FORGET_HOSTS, old)]).await?;
        Ok(())
    }

    /// Takes one row left behind, if no other process was faster, and tells its node.
    async fn take(&self, row: Map<String, Value>, now: i64) {
        let text = |key: &str| row.get(key).and_then(Value::as_str).unwrap_or_default();
        let attempts = row.get("attempts").and_then(Value::as_i64).unwrap_or(0);
        let gone = Gone {
            id: text("id").to_owned(),
            namespace: text("namespace").to_owned(),
            session: serde_json::from_str(text("session_json")).unwrap_or_default(),
            attempts: attempts + 1,
        };
        let of = vec![
            json!(self.engine.worker()),
            json!(now),
            json!(gone.id),
            json!(text("host")),
            json!(attempts),
        ];
        match self.db.run(&[statement(TAKE, of)]).await {
            Ok(done) if done.first().is_some_and(|r| r.rows_affected == 1) => {
                blok_engine::rest().wake();
                self.tell(gone).await;
            }
            Ok(_) => {}
            Err(err) => self.log(&gone.namespace, err.code.as_str()),
        }
    }

    fn log(&self, namespace: &str, why: &str) {
        let log = self.engine.logger();
        log.error(&format!(
            "realtime.socketio {namespace}: disconnect failed: {why}"
        ));
    }
}

/// Looks every [`EVERY`] for as long as the endpoint is there.
pub(super) async fn watch(io: Weak<SocketIo>) {
    loop {
        {
            let Some(io) = io.upgrade() else { return };
            let _work = blok_engine::freeze().background().await;
            if let Some(leaving) = &io.leaving
                && let Err(err) = blok_engine::rest().looking(leaving.look()).await
            {
                leaving.log("(all)", err.code.as_str());
            }
        }
        blok_engine::rest().pause(EVERY).await;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use blok_domain::{ErrorCategory, JsonSchema, NodeContract};
    use blok_engine::{EngineBuilder, NodeContext, NodeHandler};
    use blok_store_sql::SqlStore;

    use super::*;

    /// Keeps what it is told; fails first as many times as it is made to.
    struct Told {
        contract: NodeContract,
        heard: Mutex<Vec<Value>>,
        fails: AtomicI64,
    }

    #[async_trait]
    impl NodeHandler for Told {
        fn contract(&self) -> &NodeContract {
            &self.contract
        }

        async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
            if self.fails.fetch_sub(1, Ordering::SeqCst) > 0 {
                return Err(BlokError::new(
                    "down",
                    "Later.",
                    "inbox/left@1",
                    ErrorCategory::Dependency,
                ));
            }
            self.heard.lock().unwrap().push(input);
            Ok(json!({}))
        }
    }

    struct World {
        db: Arc<SqlStore>,
        told: Arc<Told>,
    }

    impl World {
        async fn new() -> Self {
            let object = || JsonSchema::kind("object");
            let mut contract = NodeContract::new("inbox/left@1", object(), object());
            contract.errors = vec!["down".to_owned()];
            Self {
                db: Arc::new(SqlStore::in_memory_sqlite().await.unwrap()),
                told: Arc::new(Told {
                    contract,
                    heard: Mutex::default(),
                    fails: AtomicI64::new(0),
                }),
            }
        }

        /// One more process of the app.
        fn process(&self) -> Leaving {
            let (engine, _) = EngineBuilder::new()
                .node(Arc::clone(&self.told) as Arc<dyn NodeHandler>)
                .sql(Arc::clone(&self.db) as Arc<dyn SqlGateway>)
                .build()
                .unwrap();
            let config = serde_json::from_value(json!({ "namespaces": { "/inbox": {
                "connect": "inbox/connect@1", "channels": ["inbox:"], "disconnect": "inbox/left@1"
            } } }))
            .unwrap();
            Leaving::of(&config, &Arc::new(engine)).unwrap()
        }

        fn heard(&self) -> Vec<Value> {
            std::mem::take(&mut *self.told.heard.lock().unwrap())
        }

        async fn sql(&self, sql: &str) -> i64 {
            let done = self.db.run(&[statement(sql, vec![])]).await.unwrap();
            let row = done[0].rows.first();
            row.and_then(|r| r.get("n"))
                .and_then(Value::as_i64)
                .unwrap_or(0)
        }

        async fn kept(&self) -> i64 {
            self.sql("SELECT COUNT(*) AS n FROM blok_sockets").await
        }
    }

    fn gone(session: &Value, others: i64) -> Value {
        json!({ "namespace": "/inbox", "session": session, "others": others })
    }

    #[tokio::test]
    async fn the_node_knows_whether_the_session_is_open_elsewhere() {
        let world = World::new().await;
        let (a, b) = (world.process(), world.process());
        let (ana, bia) = (json!({ "user": "ana" }), json!({ "user": "bia" }));
        let here = a.opened("1", "/inbox", &ana).await.unwrap().unwrap();
        let there = b.opened("1", "/inbox", &ana).await.unwrap().unwrap();
        b.opened("2", "/inbox", &bia).await.unwrap();
        assert_eq!(a.opened("2", "/other", &ana).await.unwrap(), None);

        a.left(here.clone(), "/inbox".to_owned(), ana.clone()).await;
        assert_eq!(world.heard(), [gone(&ana, 1)]);
        b.left(there, "/inbox".to_owned(), ana.clone()).await;
        assert_eq!(world.heard(), [gone(&ana, 0)]);
        // Once.
        a.left(here, "/inbox".to_owned(), ana).await;
        a.look().await.unwrap();
        b.look().await.unwrap();
        assert_eq!((world.heard(), world.kept().await), (vec![], 1));
    }

    #[tokio::test]
    async fn the_clients_of_a_server_that_died_are_told_by_one_of_the_others() {
        let world = World::new().await;
        let (dead, a, b) = (world.process(), world.process(), world.process());
        let ana = json!({ "user": "ana" });
        dead.opened("1", "/inbox", &ana).await.unwrap();
        a.look().await.unwrap();
        assert_eq!(world.heard(), Vec::<Value>::new(), "it is still there");
        world.sql("UPDATE blok_socket_hosts SET until_ms = 1").await;
        let (one, two) = tokio::join!(a.look(), b.look());
        one.unwrap();
        two.unwrap();
        assert_eq!(world.heard(), [gone(&ana, 0)]);
        assert_eq!(world.kept().await, 0);
    }

    #[tokio::test]
    async fn a_node_that_fails_is_asked_again_and_not_for_ever() {
        let world = World::new().await;
        let a = world.process();
        let ana = json!({ "user": "ana" });
        for (fails, tries, heard) in [(1, 2, 1), (99, MAX_TRIES, 0)] {
            world.told.fails.store(fails, Ordering::SeqCst);
            let id = a.opened("1", "/inbox", &ana).await.unwrap().unwrap();
            a.left(id, "/inbox".to_owned(), ana.clone()).await;
            for _ in 1..tries {
                a.look().await.unwrap();
                assert_eq!(world.kept().await, 1, "not again at once");
                world.sql("UPDATE blok_sockets SET closed_at_ms = 1").await;
                a.look().await.unwrap();
            }
            assert_eq!(world.heard().len(), heard);
            assert_eq!(world.kept().await, 0);
        }
    }
}
