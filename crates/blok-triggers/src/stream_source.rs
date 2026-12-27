//! Keeps a stream's source listening (`trigger.stream.source`, ADR 0061): one replica holds it by
//! a lease, calls its node, and calls it again when it returns. The node's messages reach the
//! stream through [`Inbox`], which stores them before the node may acknowledge them, and makes it
//! wait while the consumers are far behind, so a broker's backlog stays at the broker.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use blok_domain::{BlokError, NEXT_AT, NodeContract, StreamSource};
use blok_engine::streams::register;
use blok_engine::streams_source::{
    CODE_SOURCE_LOST, MessageSink, NextCall, SourceFeed, SourceMessage, behind_by, claim_source,
    declare_source, deliver, plan_first_call, release_source, settle_source,
};
use blok_engine::{Clock, Engine, SqlGateway};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::stream::{STREAM_LEASE_MS, retry_after_ms};

/// Records a group may have to run before the source waits.
pub const MAX_UNREAD: u64 = 10_000;
/// Messages stored between two looks at how far behind the groups are.
const CHECK_EVERY: u64 = 1_000;
/// How long a source waits before it looks again.
const FULL_WAIT: Duration = Duration::from_millis(500);
/// The longest wait before a source whose broker does not answer listens again.
const BACKOFF_CAP_MS: u64 = 60_000;
/// The same for one that polls: each try of an app that sleeps wakes it.
const POLL_BACKOFF_CAP_MS: u64 = 15 * 60_000;

/// What one call of a source did.
#[derive(Debug)]
pub enum SourcePoll {
    /// Another replica listens.
    NotHeld,
    /// The node returned, having delivered this many messages, and one that polls said when to call
    /// it again. Also a call before that time, which the node never saw.
    Ended {
        delivered: u64,
        next_at_ms: Option<u64>,
    },
    /// The node failed, for the `attempts`th time with nothing delivered in between.
    Failed {
        attempts: u32,
        error: BlokError,
        retry_ms: u64,
    },
    /// Another replica took the source.
    Lost,
}

/// Listens to one broker for one stream.
pub struct SourceWorker {
    engine: Arc<Engine>,
    db: Arc<dyn SqlGateway>,
    clock: Arc<dyn Clock>,
    stream: String,
    partitions: u32,
    source: StreamSource,
    /// Names the node, its inputs and its connections.
    inputs: String,
    groups: Vec<String>,
    worker_id: String,
    lease_ms: u64,
    max_unread: u64,
}

impl std::fmt::Debug for SourceWorker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceWorker")
            .field("stream", &self.stream)
            .field("node", &self.source.node)
            .finish_non_exhaustive()
    }
}

impl SourceWorker {
    /// `groups` are the consumer groups that read the stream.
    pub fn new(
        engine: Arc<Engine>,
        db: Arc<dyn SqlGateway>,
        (stream, partitions, source): (String, u32, StreamSource),
        groups: Vec<String>,
        worker_id: impl Into<String>,
    ) -> Self {
        Self {
            clock: Arc::clone(engine.clock()),
            engine,
            db,
            stream,
            partitions,
            inputs: hash_of(&source),
            source,
            groups,
            worker_id: worker_id.into(),
            lease_ms: STREAM_LEASE_MS,
            max_unread: MAX_UNREAD,
        }
    }

    #[must_use]
    pub fn with_limits(mut self, lease_ms: u64, max_unread: u64) -> Self {
        self.lease_ms = lease_ms.max(30);
        self.max_unread = max_unread;
        self
    }

    pub fn stream(&self) -> &str {
        &self.stream
    }

    pub fn groups(&self) -> &[String] {
        &self.groups
    }

    pub fn node(&self) -> &str {
        &self.source.node
    }

    /// Declares the stream and its source.
    pub async fn start(&self) -> Result<(), BlokError> {
        let now = self.clock.now_ms();
        register(self.db.as_ref(), &self.stream, self.partitions, now).await?;
        declare_source(self.db.as_ref(), &self.stream, &self.source.node, now).await?;
        if self.polls() {
            plan_first_call(self.db.as_ref(), &self.stream, &self.next_call(now)).await?;
        }
        Ok(())
    }

    fn holder(&self) -> (&str, &str) {
        (&self.stream, &self.worker_id)
    }

    /// Takes the source and calls its node once, until it returns, fails, or another replica
    /// takes over.
    pub async fn poll(&self) -> Result<SourcePoll, BlokError> {
        let db = self.db.as_ref();
        let now = self.clock.now_ms();
        let Some(held) = claim_source(db, self.holder(), self.lease_ms, now).await? else {
            return Ok(SourcePoll::NotHeld);
        };
        let next = held.next.filter(|next| next.inputs == self.inputs);
        if let Some(next) = next.filter(|next| next.at_ms > now) {
            return Ok(SourcePoll::Ended {
                delivered: 0,
                next_at_ms: Some(next.at_ms),
            });
        }
        let inbox = Arc::new(Inbox {
            db: Arc::clone(&self.db),
            clock: Arc::clone(&self.clock),
            stream: self.stream.clone(),
            owner: self.worker_id.clone(),
            groups: self.groups.clone(),
            max_unread: self.max_unread,
            delivered: AtomicU64::new(0),
            unchecked: AtomicU64::new(CHECK_EVERY),
        });
        let feed = SourceFeed {
            sink: Arc::clone(&inbox) as Arc<dyn MessageSink>,
            cursor: held.cursor,
        };
        let outcome = tokio::select! {
            out = self.engine.call_source(&self.source, feed) => out,
            () = self.keep() => return Ok(SourcePoll::Lost),
        };
        let delivered = inbox.delivered.load(Ordering::Relaxed);
        let now = self.clock.now_ms();
        let error = match outcome {
            Ok(output) => {
                let next_at_ms = output.get(NEXT_AT).and_then(Value::as_u64);
                let next = next_at_ms.map(|at_ms| self.next_call(at_ms));
                settle_source(db, self.holder(), 0, None, next.as_ref(), now).await?;
                return Ok(SourcePoll::Ended {
                    delivered,
                    next_at_ms,
                });
            }
            Err(error) => error,
        };
        if error.code == CODE_SOURCE_LOST || error.message.contains(CODE_SOURCE_LOST) {
            return Ok(SourcePoll::Lost);
        }
        let before = if delivered > 0 { 0 } else { held.attempts };
        let attempts = before.saturating_add(1);
        let retry_ms = self.retry_ms(attempts, &error);
        let next = self
            .polls()
            .then(|| self.next_call(now.saturating_add(retry_ms)));
        let holder = self.holder();
        settle_source(db, holder, attempts, Some(&error), next.as_ref(), now).await?;
        Ok(SourcePoll::Failed {
            attempts,
            error,
            retry_ms,
        })
    }

    /// Whether its node says when to call it again.
    fn polls(&self) -> bool {
        let contract = self.engine.contract(&self.source.node);
        contract.is_some_and(NodeContract::is_polled_source)
    }

    fn next_call(&self, at_ms: u64) -> NextCall {
        NextCall {
            at_ms,
            inputs: self.inputs.clone(),
        }
    }

    /// How long to wait after the `attempts`th failure in a row; at least what the service asked,
    /// up to a day.
    fn retry_ms(&self, attempts: u32, error: &BlokError) -> u64 {
        if !self.polls() {
            return retry_after_ms(attempts).min(BACKOFF_CAP_MS);
        }
        let asked = error.retry_after_ms().unwrap_or(0).min(86_400_000);
        let doubled = 500_u64.saturating_mul(1 << attempts.saturating_sub(1).min(20));
        doubled.min(POLL_BACKOFF_CAP_MS).max(asked)
    }

    /// Renews the lease every third of it while the node listens; returns when it is lost.
    async fn keep(&self) {
        let every = Duration::from_millis((self.lease_ms / 3).max(10));
        loop {
            tokio::time::sleep(every).await;
            let now = self.clock.now_ms();
            let held = claim_source(self.db.as_ref(), self.holder(), self.lease_ms, now).await;
            if matches!(held, Ok(None)) {
                return;
            }
        }
    }

    /// Lets the source go (a worker that stops), so another replica listens at once.
    pub async fn release(&self) -> Result<(), BlokError> {
        release_source(self.db.as_ref(), self.holder()).await
    }
}

fn hash_of(source: &StreamSource) -> String {
    let text = json!([source.node, source.inputs, source.connect]).to_string();
    let digest = Sha256::digest(text.as_bytes());
    digest
        .iter()
        .fold(String::with_capacity(64), |mut hex, byte| {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// Where a listening node's messages go: the stream, once there is room.
struct Inbox {
    db: Arc<dyn SqlGateway>,
    clock: Arc<dyn Clock>,
    stream: String,
    owner: String,
    groups: Vec<String>,
    max_unread: u64,
    delivered: AtomicU64,
    /// Messages stored since the last look at how far behind the groups are.
    unchecked: AtomicU64,
}

impl std::fmt::Debug for Inbox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Inbox")
            .field("stream", &self.stream)
            .finish_non_exhaustive()
    }
}

impl Inbox {
    async fn wait_for_room(&self) -> Result<(), BlokError> {
        if self.unchecked.load(Ordering::Relaxed) < CHECK_EVERY.min(self.max_unread) {
            return Ok(());
        }
        while behind_by(
            self.db.as_ref(),
            &self.stream,
            &self.groups,
            self.max_unread,
        )
        .await?
        {
            tokio::time::sleep(FULL_WAIT).await;
        }
        self.unchecked.store(0, Ordering::Relaxed);
        Ok(())
    }
}

#[async_trait]
impl MessageSink for Inbox {
    async fn deliver(
        &self,
        messages: &[SourceMessage],
        cursor: Option<&Value>,
    ) -> Result<u64, BlokError> {
        self.wait_for_room().await?;
        let held = (self.stream.as_str(), self.owner.as_str());
        let now = self.clock.now_ms();
        let stored = deliver(self.db.as_ref(), held, (messages, cursor), now).await?;
        let count = messages.len() as u64;
        self.delivered.fetch_add(count, Ordering::Relaxed);
        self.unchecked.fetch_add(count, Ordering::Relaxed);
        Ok(stored)
    }
}
