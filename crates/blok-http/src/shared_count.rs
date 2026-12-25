//! One count for all replicas, by `limit/check@1` on the project database (ADR 0070). A caller's
//! count is one row, so its requests cannot each have a commit of their own: what arrives while
//! a count of the same key is under way is counted together by the next one (BLOK-353).

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use blok_domain::parse_rfc3339_ms;
use blok_engine::Engine;
use serde_json::{Value, json};
use tokio::sync::oneshot;

/// The built-in node that counts, in `blok_limits`.
const LIMIT_NODE: &str = "limit/check@1";

/// What one request was told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Told {
    pub(crate) remaining: u64,
    pub(crate) reset_ms: u64,
    /// How long until it may pass, in ms (at least 1); `None` when it did.
    pub(crate) wait_ms: Option<u64>,
}

/// The code of the error, when the database did not answer.
type Outcome = Result<Told, String>;

#[derive(Debug)]
enum Word {
    Counted(Outcome),
    /// The count under way is over, and this request makes the next one.
    Lead(Turn),
}

/// Who waits for the count of a key to end, by key; a key is here while it is being counted.
type Waiting = Arc<Mutex<HashMap<String, Vec<oneshot::Sender<Word>>>>>;

/// One limit's shared counts.
#[derive(Debug)]
pub(crate) struct SharedCount {
    /// The node's input but for `key` and `cost`.
    limit: Value,
    most: u64,
    waiting: Waiting,
}

impl SharedCount {
    /// `limit`: `limit`, `windowMs` and how it is counted (`mode` or `refill`).
    pub(crate) fn new(most: u64, limit: Value) -> Self {
        Self {
            limit,
            most,
            waiting: Waiting::default(),
        }
    }

    /// Counts one request of `key`.
    pub(crate) async fn take(&self, engine: &Engine, key: &str) -> Outcome {
        loop {
            let turn = match self.enter(key) {
                Ok(turn) => turn,
                Err(word) => match word.await {
                    Ok(Word::Counted(told)) => return told,
                    Ok(Word::Lead(turn)) => turn,
                    // Its client left in the middle of the count.
                    Err(_) => continue,
                },
            };
            let others = turn.waiting();
            let mut told = self.count(engine, key, 1 + others.len()).await.into_iter();
            let mine = told.next();
            for (other, told) in others.into_iter().zip(told) {
                let _ = other.send(Word::Counted(told));
            }
            if let Some(mine) = mine {
                return mine;
            }
        }
    }

    /// The turn to count `key`, or the word to wait for.
    fn enter(&self, key: &str) -> Result<Turn, oneshot::Receiver<Word>> {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(line) = waiting.get_mut(key) {
            let (tell, word) = oneshot::channel();
            line.push(tell);
            return Err(word);
        }
        waiting.insert(key.to_owned(), Vec::new());
        drop(waiting);
        Ok(Turn {
            waiting: Arc::clone(&self.waiting),
            key: key.to_owned(),
        })
    }

    /// Counts `requests` of `key`, as many at once as may pass, and says what each is told, the
    /// first to arrive first.
    async fn count(&self, engine: &Engine, key: &str, requests: usize) -> Vec<Outcome> {
        let mut told: Vec<Outcome> = Vec::with_capacity(requests);
        let mut cost = self.most;
        while told.len() < requests {
            let left = requests - told.len();
            cost = cost.clamp(1, u64::try_from(left).unwrap_or(u64::MAX));
            let counted = match self.ask(engine, key, cost).await {
                Ok(counted) => counted,
                Err(code) => {
                    told.resize(requests, Err(code));
                    break;
                }
            };
            if counted.wait_ms.is_none() {
                told.extend((0..cost).rev().map(|after| {
                    Ok(Told {
                        remaining: counted.remaining + after,
                        ..counted
                    })
                }));
                cost = counted.remaining;
            } else if cost > 1 {
                // Not all of them: those there is room for, or one, to hear how long to wait.
                cost = counted.remaining.min(cost - 1);
            } else {
                told.resize(requests, Ok(counted));
            }
        }
        told
    }

    async fn ask(&self, engine: &Engine, key: &str, cost: u64) -> Outcome {
        let mut input = self.limit.clone();
        input["key"] = json!(key);
        input["cost"] = json!(cost);
        let counted = engine
            .call_guard(LIMIT_NODE, input)
            .await
            .map_err(|err| err.code)?;
        let wait = counted["retryAfterMs"].as_u64().unwrap_or(1_000).max(1);
        Ok(Told {
            remaining: counted["remaining"].as_u64().unwrap_or(0),
            reset_ms: parse_rfc3339_ms(counted["resetAt"].as_str().unwrap_or_default())?,
            wait_ms: (counted["allowed"].as_bool() == Some(false)).then_some(wait),
        })
    }
}

/// The turn to count a key. Dropped, also by a client that leaves in the middle, it goes to the
/// next who waits.
#[derive(Debug)]
struct Turn {
    waiting: Waiting,
    key: String,
}

impl Turn {
    /// Those who wait now, to be counted with this turn.
    fn waiting(&self) -> Vec<oneshot::Sender<Word>> {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        let mut line = waiting
            .get_mut(&self.key)
            .map(std::mem::take)
            .unwrap_or_default();
        drop(waiting);
        // A client that left is not counted.
        line.retain(|word| !word.is_closed());
        line
    }

    /// The first who still waits; without one, nobody counts the key any more.
    fn next(&self) -> Option<oneshot::Sender<Word>> {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        let line = waiting.get_mut(&self.key)?;
        line.retain(|word| !word.is_closed());
        if line.is_empty() {
            waiting.remove(&self.key);
            return None;
        }
        Some(line.remove(0))
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        if let Some(next) = self.next() {
            // To one that left meanwhile, the turn comes back and is dropped again.
            let _ = next.send(Word::Lead(Self {
                waiting: Arc::clone(&self.waiting),
                key: std::mem::take(&mut self.key),
            }));
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::time::Duration;

    use async_trait::async_trait;
    use blok_domain::{BlokError, NodeContract};
    use blok_engine::{EngineBuilder, NodeContext, NodeHandler};

    use super::*;

    /// `limit/check@1` with one allowance of 5, slow to answer; it keeps the cost of each call.
    struct Slow {
        contract: NodeContract,
        used: Mutex<u64>,
        costs: Mutex<Vec<u64>>,
    }

    #[async_trait]
    impl NodeHandler for Slow {
        fn contract(&self) -> &NodeContract {
            &self.contract
        }

        async fn run(&self, input: Value, _ctx: &NodeContext) -> Result<Value, BlokError> {
            tokio::time::sleep(Duration::from_millis(20)).await;
            let cost = input["cost"].as_u64().unwrap();
            self.costs.lock().unwrap().push(cost);
            let mut used = self.used.lock().unwrap();
            let allowed = *used + cost <= 5;
            if allowed {
                *used += cost;
            }
            Ok(json!({ "allowed": allowed, "remaining": 5 - *used,
                "resetAt": "1970-01-01T00:00:10.000Z", "retryAfterMs": if allowed { 0 } else { 700 } }))
        }
    }

    fn app() -> (Arc<Slow>, Arc<Engine>, Arc<SharedCount>) {
        let raw = json!({ "id": LIMIT_NODE, "input": { "type": "object" }, "output": { "type": "object" } });
        let node = Arc::new(Slow {
            contract: serde_json::from_value(raw).unwrap(),
            used: Mutex::new(0),
            costs: Mutex::new(Vec::new()),
        });
        let handler = Arc::clone(&node) as Arc<dyn NodeHandler>;
        let engine = EngineBuilder::new().node(handler).build().unwrap().0;
        let count = SharedCount::new(5, json!({ "limit": 5, "windowMs": 10_000 }));
        (node, Arc::new(engine), Arc::new(count))
    }

    fn ask(
        engine: &Arc<Engine>,
        count: &Arc<SharedCount>,
        key: &'static str,
    ) -> tokio::task::JoinHandle<Outcome> {
        let (engine, count) = (Arc::clone(engine), Arc::clone(count));
        tokio::spawn(async move { count.take(&engine, key).await })
    }

    #[tokio::test(start_paused = true)]
    async fn what_arrives_during_a_count_is_counted_together() {
        let (node, engine, count) = app();
        let mut asked = Vec::new();
        for _ in 0..8 {
            asked.push(ask(&engine, &count, "a"));
        }
        let mut told = Vec::new();
        for one in asked {
            told.push(one.await.unwrap().unwrap());
        }
        let left: Vec<_> = told.iter().map(|t| (t.remaining, t.wait_ms)).collect();
        let refused = (0, Some(700));
        let passed = [(4, None), (3, None), (2, None), (1, None), (0, None)];
        assert_eq!(left[..5], passed);
        assert_eq!(left[5..], [refused; 3]);
        // The first alone; then all seven, the four there is room for, and one to hear the wait.
        assert_eq!(*node.costs.lock().unwrap(), [1, 5, 4, 1]);
        assert!(count.waiting.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_client_that_leaves_holds_nobody() {
        let (_, engine, count) = app();
        let first = ask(&engine, &count, "a");
        tokio::time::sleep(Duration::from_millis(5)).await;
        let gone = ask(&engine, &count, "a");
        let stays = ask(&engine, &count, "a");
        tokio::time::sleep(Duration::from_millis(5)).await;
        // The one who counts, and the next in line.
        first.abort();
        gone.abort();
        assert_eq!(stays.await.unwrap().unwrap().remaining, 4);
        // One who was being counted by a client that left counts for itself.
        let leads = ask(&engine, &count, "a");
        tokio::time::sleep(Duration::from_millis(5)).await;
        let next = ask(&engine, &count, "a");
        let with_it = ask(&engine, &count, "a");
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(leads.is_finished());
        next.abort();
        assert!(with_it.await.unwrap().unwrap().wait_ms.is_none());
        assert!(count.waiting.lock().unwrap().is_empty());
    }
}
