//! Several replicas as one store.
//!
//! A write goes to `copies` replicas at once, in distinct zones when there are enough, and is
//! acknowledged when a quorum has it on disk (2 of 3, 2 of 2). A read asks a replica of this host
//! first and goes on with the next one, block by block, when a replica is down or its bytes are
//! not the ones written; what it finds broken is reported for repair.

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use bytes::Bytes;
use futures::StreamExt as _;
use futures::stream::{FuturesUnordered, Stream};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::StoreError;
use crate::blob::{Block, Manifest};
use crate::metrics::Metrics;
use crate::replica::{Health, Replica, Space};

/// A replica that takes no block for this long is left out of the write.
const STALL: Duration = Duration::from_secs(15);
/// How long a replica may take to answer whether it has room.
const SPACE_TIMEOUT: Duration = Duration::from_secs(5);
/// Blocks on their way to one replica.
const IN_FLIGHT: usize = 2;
/// Blocks of a download read ahead of the client.
const READ_AHEAD: usize = 3;

/// A replica with its name and failure domain.
#[derive(Debug, Clone)]
pub struct Member {
    /// Recorded in the index as the place of each blob: never reuse one for another disk.
    pub name: String,
    /// Two copies avoid sharing a zone: a host, a rack, a provider.
    pub zone: String,
    pub replica: Arc<dyn Replica>,
}

/// The replicas, how many copies a blob gets, and how many of them make a write durable.
#[derive(Debug)]
pub struct Cluster {
    members: Vec<Member>,
    copies: usize,
    /// The last answer of each member; `None` while it does not answer.
    space: RwLock<Vec<Option<Space>>>,
    turn: AtomicU64,
    pub metrics: Arc<Metrics>,
}

/// A blob that a quorum has on disk.
#[derive(Debug)]
pub struct Written {
    pub blob: String,
    pub size: u64,
    pub placement: Vec<String>,
    /// A replica failed already: a repair is due.
    pub short: bool,
    /// Copies still being written; it answers whether all of them made it.
    pub rest: Option<JoinHandle<bool>>,
}

/// Copies that make a write durable.
fn quorum_of(copies: usize) -> usize {
    copies.min(2)
}

/// The members by the state of their copy of one blob.
#[derive(Debug, Default)]
struct Copies {
    whole: Vec<usize>,
    /// Corrupt, or missing where one should be.
    broken: Vec<usize>,
    /// One that should have it is down. Still part of the store, it is expected back with it.
    waiting: bool,
}

impl Cluster {
    /// `copies` is capped at the number of members.
    pub fn new(members: Vec<Member>, copies: usize) -> Result<Self, StoreError> {
        let mut names = HashSet::new();
        if members.is_empty() || !members.iter().all(|m| names.insert(m.name.clone())) {
            return Err(StoreError::Replica(
                "a store needs at least one replica, each with its own name".to_owned(),
            ));
        }
        let space = RwLock::new(vec![None; members.len()]);
        Ok(Self {
            copies: copies.clamp(1, members.len()),
            members,
            space,
            turn: AtomicU64::new(0),
            metrics: Arc::default(),
        })
    }

    pub fn members(&self) -> &[Member] {
        &self.members
    }

    pub fn copies(&self) -> usize {
        self.copies
    }

    pub fn quorum(&self) -> usize {
        quorum_of(self.copies)
    }

    /// Each member with its free space, `None` when it did not answer the last time.
    pub fn spaces(&self) -> Vec<(&Member, Option<Space>)> {
        let space = self.space.read().unwrap_or_else(PoisonError::into_inner);
        self.members.iter().zip(space.iter().copied()).collect()
    }

    /// Asks every member for its free space. Runs at start and every few seconds.
    pub async fn refresh(&self) {
        let answers = futures::future::join_all(self.members.iter().map(|m| async {
            match tokio::time::timeout(SPACE_TIMEOUT, m.replica.space()).await {
                Ok(Ok(space)) => Some(space),
                _ => None,
            }
        }))
        .await;
        for (member, (now, before)) in self.members.iter().zip(
            answers
                .iter()
                .zip(self.spaces().into_iter().map(|(_, space)| space)),
        ) {
            if now.is_none() && before.is_some() {
                tracing::warn!(replica = %member.name, "object replica does not answer");
            }
        }
        *self.space.write().unwrap_or_else(PoisonError::into_inner) = answers;
    }

    /// Up to `count` members for a blob, none of `taken`: those that answer first, then one per
    /// zone, then the emptiest. Members with about the same room take turns.
    fn choose(&self, count: usize, taken: &[String]) -> Vec<usize> {
        let turn = usize::try_from(self.turn.fetch_add(1, Ordering::Relaxed)).unwrap_or(0);
        let mut zones: HashSet<&str> = self
            .members
            .iter()
            .filter(|m| taken.contains(&m.name))
            .map(|m| m.zone.as_str())
            .collect();
        let spaces = self.spaces();
        let mut left: Vec<(usize, u64)> = spaces
            .iter()
            .enumerate()
            .filter(|(_, (m, _))| !taken.contains(&m.name))
            // In steps of a sixteenth of the disk, so near-equal members are equal.
            .map(|(i, (_, s))| {
                (
                    i,
                    s.map_or(0, |s| 1 + s.free.saturating_mul(16) / s.total.max(1)),
                )
            })
            .collect();
        let mut chosen = Vec::with_capacity(count);
        while chosen.len() < count && !left.is_empty() {
            let best = left
                .iter()
                .enumerate()
                .max_by_key(|(_, (i, room))| {
                    let new_zone = !zones.contains(self.members[*i].zone.as_str());
                    (*room > 0, new_zone, *room, (i + turn) % self.members.len())
                })
                .map_or(0, |(at, _)| at);
            let (index, _) = left.swap_remove(best);
            zones.insert(self.members[index].zone.as_str());
            chosen.push(index);
        }
        chosen
    }

    /// Starts writing a blob to `copies` members.
    pub fn write(&self) -> Writer {
        let targets = self.choose(self.copies, &[]);
        Writer {
            lanes: targets
                .into_iter()
                .map(|i| Lane::start(&self.members[i]))
                .collect(),
            manifest: Manifest::default(),
            copies: self.copies,
            quorum: self.quorum(),
        }
    }

    /// The members of `placement`, local ones first, then every other member: a blob may have
    /// been moved since its placement was read.
    fn readers(&self, placement: &[String]) -> Vec<&Member> {
        let mut order: Vec<&Member> = self.members.iter().collect();
        order.sort_by_key(|m| (!placement.contains(&m.name), !m.replica.is_local()));
        order
    }

    /// The blob's manifest and block `index`, from the first replica that has them whole.
    /// The flag says that a replica the blob belongs on failed.
    async fn open(
        &self,
        blob: &str,
        placement: &[String],
        index: usize,
    ) -> Result<(Manifest, Bytes, bool), StoreError> {
        let mut degraded = false;
        let mut last = StoreError::Missing;
        for member in self.readers(placement) {
            match member.replica.open(blob, index).await {
                Ok((manifest, bytes)) => return Ok((manifest, bytes, degraded)),
                Err(e) => {
                    if placement.contains(&member.name) {
                        self.report(member, blob, &e);
                        degraded = true;
                        last = e;
                    }
                }
            }
        }
        self.metrics.unreadable.fetch_add(1, Ordering::Relaxed);
        Err(last)
    }

    async fn block(
        &self,
        blob: &str,
        placement: &[String],
        manifest: &Manifest,
        index: usize,
    ) -> Result<(Bytes, bool), StoreError> {
        let mut degraded = false;
        let mut last = StoreError::Missing;
        for member in self.readers(placement) {
            match member.replica.block(blob, manifest, index).await {
                Ok(bytes) => return Ok((bytes, degraded)),
                Err(e) => {
                    if placement.contains(&member.name) {
                        self.report(member, blob, &e);
                        degraded = true;
                        last = e;
                    }
                }
            }
        }
        self.metrics.unreadable.fetch_add(1, Ordering::Relaxed);
        Err(last)
    }

    fn report(&self, member: &Member, blob: &str, e: &StoreError) {
        if matches!(e, StoreError::Corrupt(_)) {
            self.metrics.corrupt.fetch_add(1, Ordering::Relaxed);
        }
        tracing::warn!(replica = %member.name, blob, error = %e, "object replica failed a read");
    }

    /// Bytes `from..to` of a blob, checked block by block, read ahead of the consumer.
    /// `on_degraded` runs once when a replica failed on the way.
    pub async fn read<F>(
        self: &Arc<Self>,
        blob: String,
        placement: Vec<String>,
        range: std::ops::Range<u64>,
        on_degraded: F,
    ) -> Result<impl Stream<Item = Result<Bytes, StoreError>> + Send + 'static + use<F>, StoreError>
    where
        F: Fn(&str) + Send + Sync + 'static,
    {
        let block = crate::blob::BLOCK as u64;
        let first = usize::try_from(range.start / block).unwrap_or(usize::MAX);
        let last = usize::try_from(range.end.saturating_sub(1) / block).unwrap_or(usize::MAX);
        let (manifest, head, degraded) = self.open(&blob, &placement, first).await?;
        if range.end > manifest.len {
            return Err(StoreError::Corrupt(format!(
                "{blob}: shorter than the index says"
            )));
        }
        if degraded {
            on_degraded(&blob);
        }
        let ctx = Arc::new((blob, placement, manifest, on_degraded));
        let cluster = Arc::clone(self);
        let rest = futures::stream::iter(first + 1..=last)
            .map(move |index| {
                let (cluster, ctx) = (Arc::clone(&cluster), Arc::clone(&ctx));
                async move {
                    let (bytes, degraded) = cluster.block(&ctx.0, &ctx.1, &ctx.2, index).await?;
                    if degraded {
                        (ctx.3)(&ctx.0);
                    }
                    Ok((index, bytes))
                }
            })
            .buffered(READ_AHEAD);
        Ok(futures::stream::iter([Ok((first, head))])
            .chain(rest)
            .map(move |item| item.map(|(index, bytes): (usize, Bytes)| cut(&bytes, index, &range))))
    }

    /// Asks every member about its copy of a blob.
    async fn copies_of(&self, blob: &str, placement: &[String], deep: bool) -> Copies {
        let mut found = Copies::default();
        for (index, member) in self.members.iter().enumerate() {
            let placed = placement.contains(&member.name);
            match member.replica.check(blob, deep).await {
                Ok(Health::Ok) => found.whole.push(index),
                Ok(health) => {
                    if health == Health::Corrupt {
                        self.metrics.corrupt.fetch_add(1, Ordering::Relaxed);
                    }
                    if placed || health == Health::Corrupt {
                        found.broken.push(index);
                    }
                }
                Err(_) => found.waiting |= placed,
            }
        }
        found
    }

    /// Brings a blob back to `copies` whole copies. Answers its placement, or `None` when some
    /// copy could not be made now. `deep` reads every block of every copy.
    pub async fn repair(
        &self,
        blob: &str,
        placement: &[String],
        deep: bool,
    ) -> Result<Option<Vec<String>>, StoreError> {
        let Copies {
            mut whole,
            mut broken,
            waiting,
        } = self.copies_of(blob, placement, deep).await;
        if whole.is_empty() {
            self.metrics.unreadable.fetch_add(1, Ordering::Relaxed);
            tracing::error!(
                blob,
                "no whole copy of the blob on any replica that answers"
            );
            return Ok(None);
        }
        // Copies found outside the placement count: the blob was moved, or written twice.
        whole.sort_by_key(|i| !placement.contains(&self.members[*i].name));
        whole.truncate(self.copies);
        let mut names: Vec<String> = whole
            .iter()
            .map(|i| self.members[*i].name.clone())
            .collect();
        broken.truncate(self.copies - whole.len());
        let mut taken = names.clone();
        taken.extend(broken.iter().map(|i| self.members[*i].name.clone()));
        let more = self
            .copies
            .saturating_sub(taken.len() + usize::from(waiting));
        broken.extend(self.choose(more, &taken));
        for target in broken {
            match self.copy(blob, &whole, target).await {
                Ok(()) => {
                    self.metrics.repaired.fetch_add(1, Ordering::Relaxed);
                    names.push(self.members[target].name.clone());
                }
                Err(e) => {
                    let replica = &self.members[target].name;
                    tracing::warn!(%replica, blob, error = %e, "object repair failed");
                }
            }
        }
        Ok((names.len() == self.copies).then_some(names))
    }

    /// Copies a blob block by block from the first of `sources` that has each one whole.
    async fn copy(&self, blob: &str, sources: &[usize], target: usize) -> Result<(), StoreError> {
        let names: Vec<String> = sources
            .iter()
            .map(|i| self.members[*i].name.clone())
            .collect();
        self.copy_to(blob, &names, self.members[target].replica.as_ref())
            .await
    }

    /// Copies a blob to any replica, a backup's folder included.
    pub async fn copy_to(
        &self,
        blob: &str,
        placement: &[String],
        target: &dyn Replica,
    ) -> Result<(), StoreError> {
        let (manifest, mut bytes, _) = self.open(blob, placement, 0).await?;
        let mut sink = target.begin().await?;
        for (index, digest) in manifest.digests.iter().enumerate() {
            if index > 0 {
                bytes = self.block(blob, placement, &manifest, index).await?.0;
            }
            sink.write(Block {
                bytes: bytes.clone(),
                digest: *digest,
            })
            .await?;
        }
        sink.finish(&manifest, blob).await
    }

    /// Writes a blob of this store to the replicas of another one.
    pub async fn pour(
        &self,
        blob: &str,
        placement: &[String],
        to: &Self,
    ) -> Result<Written, StoreError> {
        let (manifest, mut bytes, _) = self.open(blob, placement, 0).await?;
        let mut writer = to.write();
        for (index, digest) in manifest.digests.iter().enumerate() {
            if index > 0 {
                bytes = self.block(blob, placement, &manifest, index).await?.0;
            }
            writer
                .write(Block {
                    bytes: bytes.clone(),
                    digest: *digest,
                })
                .await?;
        }
        writer.finish().await
    }
}

/// The part of block `index` that lies in `range`.
fn cut(bytes: &Bytes, index: usize, range: &std::ops::Range<u64>) -> Bytes {
    let at = index as u64 * crate::blob::BLOCK as u64;
    let clamp = |x: u64| {
        usize::try_from(x.saturating_sub(at))
            .unwrap_or(usize::MAX)
            .min(bytes.len())
    };
    bytes.slice(clamp(range.start)..clamp(range.end))
}

/// The way of one blob to one replica, on a task of its own.
#[derive(Debug)]
struct Lane {
    blocks: mpsc::Sender<Block>,
    finish: oneshot::Sender<(Arc<Manifest>, Arc<str>)>,
    done: JoinHandle<Result<(), StoreError>>,
    name: String,
}

impl Lane {
    fn start(member: &Member) -> Self {
        let (blocks, mut next) = mpsc::channel::<Block>(IN_FLIGHT);
        let (finish, finished) = oneshot::channel::<(Arc<Manifest>, Arc<str>)>();
        let replica = Arc::clone(&member.replica);
        let done = tokio::spawn(async move {
            let mut sink = replica.begin().await?;
            while let Some(block) = next.recv().await {
                sink.write(block).await?;
            }
            // The writer was dropped without finishing: so is the sink, and nothing stays.
            let Ok((manifest, blob)) = finished.await else {
                return Err(StoreError::Replica("the write was given up".to_owned()));
            };
            sink.finish(&manifest, &blob).await
        });
        Self {
            blocks,
            finish,
            done,
            name: member.name.clone(),
        }
    }
}

/// A blob on its way to its replicas. Dropped before [`Writer::finish`], it leaves nothing.
#[derive(Debug)]
pub struct Writer {
    lanes: Vec<Lane>,
    manifest: Manifest,
    copies: usize,
    quorum: usize,
}

impl Writer {
    pub fn size(&self) -> u64 {
        self.manifest.len
    }

    /// Sends the next block to every replica that still takes them.
    pub async fn write(&mut self, block: Block) -> Result<(), StoreError> {
        self.manifest.push(&block);
        let sends = self.lanes.iter().map(|lane| {
            let block = block.clone();
            async move {
                matches!(
                    tokio::time::timeout(STALL, lane.blocks.send(block)).await,
                    Ok(Ok(()))
                )
            }
        });
        let mut took = futures::future::join_all(sends).await.into_iter();
        self.lanes.retain(|lane| {
            let ok = took.next().unwrap_or(false);
            if !ok {
                tracing::warn!(replica = %lane.name, "object replica left out of a write");
            }
            ok
        });
        if self.lanes.len() < self.quorum {
            return Err(StoreError::NoQuorum(format!(
                "{} of {} replicas take the write",
                self.lanes.len(),
                self.copies
            )));
        }
        Ok(())
    }

    /// Waits until a quorum has the blob on disk.
    pub async fn finish(self) -> Result<Written, StoreError> {
        let blob: Arc<str> = self.manifest.id().into();
        let size = self.manifest.len;
        let manifest = Arc::new(self.manifest);
        let mut placement = Vec::with_capacity(self.lanes.len());
        let mut waits = FuturesUnordered::new();
        for lane in self.lanes {
            drop(lane.blocks);
            let _ = lane.finish.send((Arc::clone(&manifest), Arc::clone(&blob)));
            placement.push(lane.name.clone());
            let (name, done) = (lane.name, lane.done);
            waits.push(async move { (name, done.await) });
        }
        let mut durable = 0;
        let mut why = String::new();
        while durable < self.quorum {
            match waits.next().await {
                Some((_, Ok(Ok(())))) => durable += 1,
                Some((name, result)) => {
                    why = failure(&name, result);
                    tracing::warn!(%blob, "object write: {why}");
                }
                None => return Err(StoreError::NoQuorum(why)),
            }
        }
        let short = placement.len() < self.copies || !why.is_empty();
        let rest = (!waits.is_empty()).then(|| {
            tokio::spawn(async move {
                let mut all = true;
                while let Some((name, result)) = waits.next().await {
                    if !matches!(result, Ok(Ok(()))) {
                        tracing::warn!("object write: {}", failure(&name, result));
                        all = false;
                    }
                }
                all
            })
        });
        Ok(Written {
            blob: blob.to_string(),
            size,
            placement,
            short,
            rest,
        })
    }
}

fn failure(name: &str, result: Result<Result<(), StoreError>, tokio::task::JoinError>) -> String {
    match result {
        Ok(Ok(())) => String::new(),
        Ok(Err(e)) => format!("{name}: {e}"),
        Err(e) => format!("{name}: {e}"),
    }
}
