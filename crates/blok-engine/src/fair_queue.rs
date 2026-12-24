//! Fair queues (ADR 0063): jobs of one queue kept apart by `group` (an environment, a tenant),
//! `lane` (one of its queues) and `key` (one of a lane's customers), claimed in turns under limits
//! that live in the database, so they change without a restart and hold over every replica.
//!
//! The rows are `blok_dispatch`'s, with `grp` set; `slot` is `lane` and `key` in one column, so an
//! index finds each slot's next job without reading the backlog behind it. What runs is counted
//! from the claimed rows themselves: there is no counter to leak when a worker dies.
//!
//! One claim holds an advisory lock per group on Postgres (SQLite has one writer), so two replicas
//! never both take a group's last place; a group another claim holds is left to it.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::Write as _;
use std::sync::{LazyLock, Mutex, PoisonError};

use blok_domain::BlokError;
use serde_json::{Map, Value, json};

use crate::ports::{SqlGateway, SqlResult, SqlStatement, SqlTransaction};
use crate::stdlib_db::{cell, statement};

/// Parts `lane` from `key` in `slot`; no name may hold it.
const PART: char = '\u{1f}';
/// Groups, and slots of one group, one look at the queue reads; the next look goes on from there.
const WINDOW: usize = 200;
/// Expired jobs one claim hands out, and rows one claim sets free again.
const SWEEP: i64 = 200;
/// Passes over the groups while one claim still finds jobs to take.
const PASSES: usize = 4;

const READY: &str = "queue = $1 AND pool = $2 AND grp IS NOT NULL AND status = 'pending'
    AND run_after_ms IS NULL";

/// Waits for a lock the transaction then holds to its end.
const WAIT_LOCK: &str =
    "SELECT CAST(pg_advisory_xact_lock(hashtextextended($1, 0)) AS TEXT) AS held";

/// `lane` and `key` as one column.
pub(crate) fn slot(lane: &str, key: Option<&str>) -> String {
    match key {
        Some(key) => format!("{lane}{PART}{key}"),
        None => lane.to_owned(),
    }
}

/// The lane and the key of a `slot`.
pub(crate) fn parts(slot: &str) -> (&str, Option<&str>) {
    match slot.split_once(PART) {
        Some((lane, key)) => (lane, Some(key)),
        None => (slot, None),
    }
}

/// Whether `name` can be a group, a lane, a key or a pool.
pub(crate) fn is_name(name: &str) -> bool {
    name.chars().count() <= crate::stdlib_db::MAX_KEY && !name.contains(['\0', PART])
}

/// What one claim asks for.
#[derive(Debug, Clone, Copy)]
pub struct FairClaim<'a> {
    pub queue: &'a str,
    /// Only this group's jobs, or every group's in turns.
    pub group: Option<&'a str>,
    /// Which workers may take a job (a region, a machine size); `""` when jobs name none.
    pub pool: &'a str,
    pub worker: &'a str,
    pub max: usize,
    pub lease_ms: i64,
    pub now_ms: i64,
    /// Whether the claim also hands out, once, the jobs whose `ttl` ran out unclaimed.
    pub expired: bool,
}

/// A claimed job, or one whose `ttl` ran out before anyone took it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FairJob {
    pub id: String,
    pub group: String,
    pub lane: String,
    pub key: Option<String>,
    pub payload: Value,
    pub attempt: u32,
    pub max_attempts: Option<u32>,
    pub created_at_ms: i64,
}

/// What one claim took.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FairClaimed {
    pub jobs: Vec<FairJob>,
    /// Jobs whose `ttl` ran out before their first claim: they left the queue with this claim.
    pub expired: Vec<FairJob>,
    /// There may be more to take right now.
    pub more: bool,
}

/// Where the statements of one claim run: the transaction it opened, or the one its step is in.
enum Unit<'a> {
    Own(&'a dyn SqlTransaction),
    Joined(&'a dyn SqlGateway),
}

impl Unit<'_> {
    async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        match self {
            Self::Own(tx) => tx.run(statements, false).await,
            Self::Joined(db) => db.run(statements).await,
        }
    }
}

/// Takes up to `max` jobs, in one transaction (the calling step's when it has one).
pub async fn claim(db: &dyn SqlGateway, ask: FairClaim<'_>) -> Result<FairClaimed, BlokError> {
    let tx = match db.begin().await {
        Ok(tx) => tx,
        // Inside a `transaction` block: the claim is part of it.
        Err(e) if e.code == "sql_transaction_unavailable" => {
            return claim_in(&Unit::Joined(db), ask).await;
        }
        Err(e) => return Err(e),
    };
    match claim_in(&Unit::Own(tx.as_ref()), ask).await {
        Ok(claimed) => {
            tx.commit(None).await?;
            Ok(claimed)
        }
        Err(e) => {
            let _ = tx.rollback().await;
            Err(e)
        }
    }
}

/// One claim under way.
struct Claiming<'a> {
    unit: &'a Unit<'a>,
    ask: FairClaim<'a>,
    postgres: bool,
    limits: Limits,
    /// Groups this claim holds the lock of, and those another claim holds.
    held: BTreeSet<String>,
    busy: bool,
    /// The last look did not reach the end of the groups, or of a group's slots.
    cut: bool,
    jobs: Vec<FairJob>,
}

async fn claim_in(unit: &Unit<'_>, ask: FairClaim<'_>) -> Result<FairClaimed, BlokError> {
    let probe = statement("SELECT (1 = 1) AS probe", Vec::new());
    let done = unit.run(&[probe]).await?;
    let postgres = rows(&done, 0).first().and_then(|r| r.get("probe")) == Some(&Value::Bool(true));
    let mut claiming = Claiming {
        unit,
        ask,
        postgres,
        limits: Limits::default(),
        held: BTreeSet::new(),
        busy: false,
        cut: false,
        jobs: Vec::new(),
    };
    let expired = claiming.sweep().await?;
    claiming.take().await?;
    let full = claiming.jobs.len() >= ask.max;
    Ok(FairClaimed {
        more: full || claiming.busy || claiming.cut || count(expired.len()) == SWEEP,
        jobs: claiming.jobs,
        expired,
    })
}

impl Claiming<'_> {
    /// Frees jobs whose lease ran out, makes due the ones whose delay ended, and removes those
    /// whose `ttl` did.
    async fn sweep(&self) -> Result<Vec<FairJob>, BlokError> {
        let FairClaim { queue, now_ms, .. } = self.ask;
        let skip = if self.postgres {
            "FOR UPDATE SKIP LOCKED"
        } else {
            ""
        };
        let due = |what: &str, when: &str| {
            format!(
                "{what} WHERE id IN (SELECT id FROM blok_dispatch WHERE queue = $1
                     AND grp IS NOT NULL AND {when} LIMIT $3 {skip}) AND {when}"
            )
        };
        let params = || vec![json!(queue), json!(now_ms), json!(SWEEP)];
        let mut list = vec![
            statement(
                &due(
                    "UPDATE blok_dispatch
                         SET status = 'pending', claimed_by = NULL, lease_until_ms = NULL",
                    "status = 'claimed' AND lease_until_ms <= $2",
                ),
                params(),
            ),
            statement(
                &due(
                    "UPDATE blok_dispatch SET run_after_ms = NULL",
                    "status = 'pending' AND run_after_ms <= $2",
                ),
                params(),
            ),
        ];
        if self.ask.expired {
            let gone = due(
                "DELETE FROM blok_dispatch",
                "status = 'pending' AND expires_at_ms <= $2",
            );
            list.push(statement(&format!("{gone} RETURNING {JOB}"), params()));
        }
        let done = self.unit.run(&list).await?;
        rows(&done, 2).iter().map(job).collect()
    }

    /// Passes over the groups, those with the fewest jobs running first, until the claim is full
    /// or a pass takes nothing.
    async fn take(&mut self) -> Result<(), BlokError> {
        let mut running = self.look().await?;
        for _ in 0..PASSES {
            let before = self.jobs.len();
            let mut turns: Vec<String> = running.keys().cloned().collect();
            turns.sort_by_cached_key(|g| (running[g], self.served(g, None), g.clone()));
            let mut left = turns.len();
            for group in turns {
                let open = self.open(&running);
                if open == 0 {
                    return Ok(());
                }
                let share = open.div_ceil(left).max(1);
                left -= 1;
                let room = self.limits.group(&group) - running[&group];
                if room <= 0 || !self.hold(&group, false).await? {
                    continue;
                }
                let now_running = self.take_from(&group, share).await?;
                running.insert(group, now_running);
            }
            if self.jobs.len() == before {
                break;
            }
        }
        if self.jobs.is_empty() && self.held.is_empty() && self.busy {
            return self.wait_for_one(running).await;
        }
        Ok(())
    }

    /// Every group with something to take is held by another claim: waits for the first one, since
    /// what is left there is this claim's.
    async fn wait_for_one(&mut self, running: BTreeMap<String, i64>) -> Result<(), BlokError> {
        let first = running
            .into_iter()
            .filter(|(group, running)| self.limits.group(group) > *running)
            .min_by_key(|(_, running)| *running);
        if let Some((group, _)) = first {
            self.hold(&group, true).await?;
            self.busy = false;
            self.take_from(&group, self.ask.max).await?;
        }
        Ok(())
    }

    /// How many more jobs this claim may take, by its `max` and the queue's own limit.
    fn open(&self, running: &BTreeMap<String, i64>) -> usize {
        let left = self.ask.max.saturating_sub(self.jobs.len());
        let Some(total) = self.limits.queue_total else {
            return left;
        };
        let others = self.limits.running_elsewhere;
        let room = total - others - running.values().sum::<i64>();
        left.min(usize::try_from(room.max(0)).unwrap_or(usize::MAX))
    }

    /// The groups with a job to take and how many each has running, and the limits above a lane.
    async fn look(&mut self) -> Result<BTreeMap<String, i64>, BlokError> {
        let FairClaim {
            queue, pool, group, ..
        } = self.ask;
        self.lock_whole_queue().await?;
        let place = format!("{queue}{PART}{pool}");
        let from = seen(|seen| seen.cursors.get(&place).cloned());
        let groups = match group {
            Some(group) => vec![group.to_owned()],
            None => self.names("grp", "", &[], &place, from).await?,
        };
        let done = self
            .unit
            .run(&[
                statement(
                    "SELECT grp, COUNT(*) AS running FROM blok_dispatch
                     WHERE queue = $1 AND grp IS NOT NULL AND status = 'claimed' GROUP BY grp",
                    vec![json!(queue)],
                ),
                statement(
                    &format!(
                        "SELECT level, grp, slot, total, each FROM blok_queue_limits
                         WHERE queue = $1 AND level = 1 AND {CURRENT} AND grp IN ({})",
                        self.listed("$3")
                    ),
                    vec![json!(queue), json!(self.ask.now_ms), list(&groups)],
                ),
            ])
            .await?;
        self.limits.read(rows(&done, 1));
        let mut running: BTreeMap<String, i64> = groups.into_iter().map(|g| (g, 0)).collect();
        for row in rows(&done, 0) {
            let n = cell(row, "running").unwrap_or(0);
            match running.get_mut(text(row, "grp")) {
                Some(running) => *running = n,
                None => self.limits.running_elsewhere += n,
            }
        }
        Ok(running)
    }

    /// Reads the queue's own limit; a queue with a total is claimed by one worker at a time.
    async fn lock_whole_queue(&mut self) -> Result<(), BlokError> {
        let FairClaim { queue, now_ms, .. } = self.ask;
        let read = statement(
            &format!(
                "SELECT level, grp, slot, total, each FROM blok_queue_limits
                 WHERE queue = $1 AND level = 0 AND {CURRENT}"
            ),
            vec![json!(queue), json!(now_ms)],
        );
        let done = self.unit.run(&[read]).await?;
        self.limits.read(rows(&done, 0));
        if self.postgres && self.limits.queue_total.is_some() {
            let name = json!(format!("blok:fair:{queue}"));
            self.unit.run(&[statement(WAIT_LOCK, vec![name])]).await?;
        }
        Ok(())
    }

    /// Up to [`WINDOW`] distinct values of `column` with a job to take, from `from` on. Each is one
    /// step down the index, however many jobs wait behind it.
    async fn names(
        &mut self,
        column: &str,
        and: &str,
        extra: &[Value],
        place: &str,
        from: Option<String>,
    ) -> Result<Vec<String>, BlokError> {
        let at = extra.len() + 3;
        let start = if from.is_some() { ">" } else { ">=" };
        let sql = format!(
            "WITH RECURSIVE n(v) AS (
                SELECT MIN({column}) FROM blok_dispatch
                    WHERE {READY} {and} AND {column} {start} ${at}
                UNION ALL
                SELECT (SELECT MIN({column}) FROM blok_dispatch
                    WHERE {READY} {and} AND {column} > n.v) FROM n WHERE n.v IS NOT NULL)
             SELECT v FROM n WHERE v IS NOT NULL LIMIT {WINDOW}"
        );
        let mut params = vec![json!(self.ask.queue), json!(self.ask.pool)];
        params.extend_from_slice(extra);
        params.push(json!(from.unwrap_or_default()));
        let done = self.unit.run(&[statement(&sql, params)]).await?;
        let found: Vec<String> = rows(&done, 0)
            .iter()
            .map(|row| text(row, "v").to_owned())
            .collect();
        let last = (found.len() == WINDOW).then(|| found.last().cloned());
        self.cut |= last.is_some();
        seen(|seen| match last.flatten() {
            Some(last) => seen.cursors.insert(place.to_owned(), last),
            None => seen.cursors.remove(place),
        });
        Ok(found)
    }

    /// Takes the group's lock; false when another claim holds it.
    async fn hold(&mut self, group: &str, wait: bool) -> Result<bool, BlokError> {
        if !self.postgres || self.held.contains(group) {
            return Ok(true);
        }
        let name = json!(format!("blok:fair:{}{PART}{group}", self.ask.queue));
        let sql = if wait {
            WAIT_LOCK
        } else {
            "SELECT pg_try_advisory_xact_lock(hashtextextended($1, 0)) AS held"
        };
        let done = self.unit.run(&[statement(sql, vec![name])]).await?;
        let taken = rows(&done, 0).first().and_then(|r| r.get("held"));
        let held = wait || taken == Some(&Value::Bool(true));
        if held {
            self.held.insert(group.to_owned());
        }
        self.busy |= !held;
        Ok(held)
    }

    /// Takes up to `share` jobs of a group whose lock this claim holds; answers how many the group
    /// has running then.
    async fn take_from(&mut self, group: &str, share: usize) -> Result<i64, BlokError> {
        let FairClaim { queue, pool, .. } = self.ask;
        let place = format!("{queue}{PART}{pool}{PART}{group}");
        let from = seen(|seen| seen.cursors.get(&place).cloned());
        let slots = self
            .names("slot", "AND grp = $3", &[json!(group)], &place, from)
            .await?;
        let mut load = self.load(group, &slots).await?;
        let room = self.limits.group(group) - load.running;
        let share = share.min(usize::try_from(room.max(0)).unwrap_or(usize::MAX));
        let open: Vec<&String> = slots
            .iter()
            .filter(|s| self.limits.room(group, s, &load) > 0)
            .collect();
        if share == 0 || open.is_empty() {
            return Ok(load.running);
        }
        let waiting = self.waiting(group, &open, share).await?;
        self.also_limits(group, &waiting).await?;
        let turn = |slot: &str| self.served(group, Some(slot));
        let picked = choose(group, waiting, share, &self.limits, &mut load, turn);
        self.mark(&picked).await?;
        Ok(load.running)
    }

    /// What runs in a group by slot, read under its lock, and the limits of `slots`.
    async fn load(&mut self, group: &str, slots: &[String]) -> Result<Load, BlokError> {
        let count = statement(
            "SELECT slot, also_json, COUNT(*) AS running FROM blok_dispatch
             WHERE queue = $1 AND grp = $2 AND status = 'claimed' GROUP BY slot, also_json",
            vec![json!(self.ask.queue), json!(group)],
        );
        let limits = self.slot_limits(group, slots);
        let done = self.unit.run(&[count, limits]).await?;
        self.limits.read(rows(&done, 1));
        let mut load = Load::default();
        for row in rows(&done, 0) {
            load.add(
                text(row, "slot"),
                &also(row),
                cell(row, "running").unwrap_or(0),
            );
        }
        Ok(load)
    }

    fn slot_limits(&self, group: &str, slots: &[String]) -> SqlStatement {
        let lanes = slots.iter().map(|s| parts(s).0.to_owned());
        let names: BTreeSet<String> = lanes.chain(slots.iter().cloned()).collect();
        statement(
            &format!(
                "SELECT level, grp, slot, total, each FROM blok_queue_limits
                 WHERE queue = $1 AND {CURRENT} AND level IN (2, 3) AND grp = $3 AND slot IN ({})",
                self.listed("$4")
            ),
            vec![
                json!(self.ask.queue),
                json!(self.ask.now_ms),
                json!(group),
                list(names),
            ],
        )
    }

    /// The limits of the extra slots the waiting jobs also need.
    async fn also_limits(&mut self, group: &str, waiting: &[Waiting]) -> Result<(), BlokError> {
        let also: BTreeSet<String> = waiting.iter().flat_map(|w| w.also.clone()).collect();
        if also.is_empty() {
            return Ok(());
        }
        let slots: Vec<String> = also.into_iter().collect();
        let done = self.unit.run(&[self.slot_limits(group, &slots)]).await?;
        self.limits.read(rows(&done, 0));
        Ok(())
    }

    /// The first jobs of each open slot: enough for its share of `share` twice over.
    async fn waiting(
        &self,
        group: &str,
        open: &[&String],
        share: usize,
    ) -> Result<Vec<Waiting>, BlokError> {
        let each = (share * 2).div_ceil(open.len()).clamp(1, share);
        let first = |slot: &str| {
            format!(
                "SELECT id FROM blok_dispatch WHERE {READY} AND grp = $3 AND slot = {slot}
                 AND (expires_at_ms IS NULL OR expires_at_ms > $5)
                 ORDER BY order_ms, id LIMIT $6"
            )
        };
        let from = if self.postgres {
            format!(
                "json_array_elements_text(CAST($4 AS json)) AS s(slot)
                 CROSS JOIN LATERAL ({}) AS f JOIN blok_dispatch d ON d.id = f.id",
                first("s.slot")
            )
        } else {
            format!(
                "json_each($4) AS s JOIN blok_dispatch d ON d.id IN ({})",
                first("s.value")
            )
        };
        let sql = format!(
            "SELECT d.id, d.slot, d.order_ms, d.also_json FROM {from} ORDER BY d.order_ms, d.id"
        );
        let params = vec![
            json!(self.ask.queue),
            json!(self.ask.pool),
            json!(group),
            list(open),
            json!(self.ask.now_ms),
            json!(each),
        ];
        let done = self.unit.run(&[statement(&sql, params)]).await?;
        Ok(rows(&done, 0).iter().map(waiting_job).collect())
    }

    async fn mark(&mut self, picked: &[String]) -> Result<(), BlokError> {
        if picked.is_empty() {
            return Ok(());
        }
        let sql = format!(
            "UPDATE blok_dispatch SET status = 'claimed', claimed_by = $1, lease_until_ms = $2,
                 attempts = attempts + 1, expires_at_ms = NULL
             WHERE id IN ({}) AND status = 'pending' RETURNING {JOB}",
            self.listed("$3")
        );
        let until = self.ask.now_ms.saturating_add(self.ask.lease_ms);
        let params = vec![json!(self.ask.worker), json!(until), list(picked)];
        let done = self.unit.run(&[statement(&sql, params)]).await?;
        let mut taken: HashMap<String, FairJob> = HashMap::new();
        for row in rows(&done, 0) {
            let job = job(row)?;
            taken.insert(job.id.clone(), job);
        }
        let taken: Vec<FairJob> = picked.iter().filter_map(|id| taken.remove(id)).collect();
        seen(|seen| {
            for job in &taken {
                seen.serve(
                    self.ask.queue,
                    &job.group,
                    &slot(&job.lane, job.key.as_deref()),
                );
            }
        });
        self.jobs.extend(taken);
        Ok(())
    }

    /// When this process last took a job of the group, or of one of its slots (0: never).
    fn served(&self, group: &str, slot: Option<&str>) -> u64 {
        let name = turn_name(self.ask.queue, group, slot);
        seen(|seen| seen.turns.get(&name).copied().unwrap_or(0))
    }

    /// The values of the JSON list parameter `at`, as a subquery.
    fn listed(&self, at: &str) -> String {
        if self.postgres {
            format!("SELECT json_array_elements_text(CAST({at} AS json))")
        } else {
            format!("SELECT value FROM json_each({at})")
        }
    }
}

/// A job that waits, as [`choose`] sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Waiting {
    id: String,
    slot: String,
    order_ms: i64,
    also: Vec<String>,
}

/// Picks up to `share` jobs (in `order_ms` order within a slot): each time from the slot with the
/// fewest running, then the one served longest ago, then the oldest job. A job goes only when its
/// slot and every slot it `also` needs have room, and then counts in all of them.
fn choose(
    group: &str,
    waiting: Vec<Waiting>,
    share: usize,
    limits: &Limits,
    load: &mut Load,
    turn: impl Fn(&str) -> u64,
) -> Vec<String> {
    let mut slots: BTreeMap<String, VecDeque<Waiting>> = BTreeMap::new();
    for job in waiting {
        slots.entry(job.slot.clone()).or_default().push_back(job);
    }
    let turns: BTreeMap<String, u64> = slots.keys().map(|s| (s.clone(), turn(s))).collect();
    let mut picked = Vec::new();
    while picked.len() < share {
        for jobs in slots.values_mut() {
            while jobs
                .front()
                .is_some_and(|job| !limits.admits(group, job, load))
            {
                jobs.pop_front();
            }
        }
        let next = slots
            .iter()
            .filter_map(|(slot, jobs)| {
                let head = jobs.front()?;
                let rank = (load.of_slot(slot), turns[slot], head.order_ms);
                Some((rank, slot.clone()))
            })
            .min();
        let Some((_, slot)) = next else { break };
        if let Some(job) = slots.get_mut(&slot).and_then(VecDeque::pop_front) {
            load.add(&job.slot, &job.also, 1);
            picked.push(job.id);
        }
    }
    picked
}

/// What runs in one group.
#[derive(Debug, Clone, Default)]
struct Load {
    running: i64,
    lanes: HashMap<String, i64>,
    slots: HashMap<String, i64>,
}

impl Load {
    fn add(&mut self, slot: &str, also: &[String], n: i64) {
        self.running += n;
        let slots: BTreeSet<&str> = std::iter::once(slot)
            .chain(also.iter().map(String::as_str))
            .collect();
        let lanes: BTreeSet<&str> = slots.iter().map(|s| parts(s).0).collect();
        for lane in lanes {
            *self.lanes.entry(lane.to_owned()).or_default() += n;
        }
        for slot in slots {
            *self.slots.entry(slot.to_owned()).or_default() += n;
        }
    }

    fn of_slot(&self, slot: &str) -> i64 {
        self.slots.get(slot).copied().unwrap_or(0)
    }

    fn of_lane(&self, lane: &str) -> i64 {
        self.lanes.get(lane).copied().unwrap_or(0)
    }
}

/// `total` caps a level, `each` is what every child of it gets when it has no total of its own.
#[derive(Debug, Clone, Copy, Default)]
struct Limit {
    total: Option<i64>,
    each: Option<i64>,
}

#[derive(Debug, Clone, Default)]
struct Limits {
    queue_total: Option<i64>,
    each_group: Option<i64>,
    groups: HashMap<String, Limit>,
    /// By group and lane, or group and slot.
    lanes: HashMap<(String, String), Limit>,
    keys: HashMap<(String, String), Limit>,
    /// Running in groups this claim does not look at.
    running_elsewhere: i64,
}

impl Limits {
    fn read(&mut self, rows: &[Map<String, Value>]) {
        for row in rows {
            let limit = Limit {
                total: cell(row, "total"),
                each: cell(row, "each"),
            };
            let group = text(row, "grp").to_owned();
            let at = (group.clone(), text(row, "slot").to_owned());
            match cell(row, "level") {
                Some(0) => {
                    self.queue_total = limit.total;
                    self.each_group = limit.each;
                }
                Some(1) => {
                    self.groups.insert(group, limit);
                }
                Some(2) => {
                    self.lanes.insert(at, limit);
                }
                _ => {
                    self.keys.insert(at, limit);
                }
            }
        }
    }

    fn group(&self, group: &str) -> i64 {
        let own = self.groups.get(group).and_then(|l| l.total);
        own.or(self.each_group).unwrap_or(i64::MAX)
    }

    /// How many more jobs a slot may run, by its lane's limit and its own.
    fn room(&self, group: &str, slot: &str, load: &Load) -> i64 {
        let (lane, _) = parts(slot);
        let of_lane = self.lanes.get(&(group.to_owned(), lane.to_owned()));
        let of_key = self.keys.get(&(group.to_owned(), slot.to_owned()));
        let lane_total = of_lane
            .and_then(|l| l.total)
            .or_else(|| self.groups.get(group).and_then(|l| l.each));
        let slot_total = of_key
            .and_then(|l| l.total)
            .or_else(|| of_lane.and_then(|l| l.each));
        let left = |total: Option<i64>, running: i64| total.map_or(i64::MAX, |t| t - running);
        left(lane_total, load.of_lane(lane)).min(left(slot_total, load.of_slot(slot)))
    }

    fn admits(&self, group: &str, job: &Waiting, load: &Load) -> bool {
        std::iter::once(&job.slot)
            .chain(&job.also)
            .all(|slot| self.room(group, slot, load) > 0)
    }
}

/// The columns [`job`] reads.
const JOB: &str =
    "id, grp, slot, payload_json, attempts, max_attempts, COALESCE(created_at_ms, 0) AS created_ms";

/// A limit that has not run out (`$2` is now).
const CURRENT: &str = "(expires_at_ms IS NULL OR expires_at_ms > $2)";

fn job(row: &Map<String, Value>) -> Result<FairJob, BlokError> {
    let (lane, key) = parts(text(row, "slot"));
    let whole = |column: &str| cell(row, column).and_then(|n| u32::try_from(n).ok());
    let payload = serde_json::from_str(text(row, "payload_json")).map_err(|e| {
        BlokError::unexpected(format!("A queued payload is not JSON: {e}."), "queue")
    })?;
    Ok(FairJob {
        id: text(row, "id").to_owned(),
        group: text(row, "grp").to_owned(),
        lane: lane.to_owned(),
        key: key.map(ToOwned::to_owned),
        payload,
        attempt: whole("attempts").unwrap_or(0),
        max_attempts: whole("max_attempts"),
        created_at_ms: cell(row, "created_ms").unwrap_or(0),
    })
}

fn waiting_job(row: &Map<String, Value>) -> Waiting {
    Waiting {
        id: text(row, "id").to_owned(),
        slot: text(row, "slot").to_owned(),
        order_ms: cell(row, "order_ms").unwrap_or(0),
        also: also(row),
    }
}

/// The extra slots a job needs.
fn also(row: &Map<String, Value>) -> Vec<String> {
    serde_json::from_str(text(row, "also_json")).unwrap_or_default()
}

fn text<'a>(row: &'a Map<String, Value>, column: &str) -> &'a str {
    row.get(column).and_then(Value::as_str).unwrap_or_default()
}

fn rows(done: &[SqlResult], at: usize) -> &[Map<String, Value>] {
    done.get(at).map(|r| r.rows.as_slice()).unwrap_or_default()
}

/// A list of names as one JSON parameter.
fn list(names: impl IntoIterator<Item = impl AsRef<str>>) -> Value {
    let names: Vec<Value> = names.into_iter().map(|n| json!(n.as_ref())).collect();
    json!(Value::Array(names).to_string())
}

fn count(n: usize) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

/// Whose turn it is, as this process saw it: where each long look stopped, and when each group and
/// slot was last served. Lost with the process, which only means the turns start over.
#[derive(Default)]
struct Seen {
    cursors: HashMap<String, String>,
    turns: HashMap<String, u64>,
    clock: u64,
}

const SEEN_MAX: usize = 50_000;

static SEEN: LazyLock<Mutex<Seen>> = LazyLock::new(Mutex::default);

fn seen<T>(with: impl FnOnce(&mut Seen) -> T) -> T {
    with(&mut SEEN.lock().unwrap_or_else(PoisonError::into_inner))
}

impl Seen {
    fn serve(&mut self, queue: &str, group: &str, slot: &str) {
        if self.turns.len() >= SEEN_MAX {
            self.turns.clear();
        }
        self.clock += 1;
        for name in [
            turn_name(queue, group, None),
            turn_name(queue, group, Some(slot)),
        ] {
            self.turns.insert(name, self.clock);
        }
    }
}

fn turn_name(queue: &str, group: &str, slot: Option<&str>) -> String {
    let mut name = format!("{queue}{PART}{group}");
    if let Some(slot) = slot {
        let _ = write!(name, "{PART}{slot}");
    }
    name
}

/// Brings a queue under fair claims: its jobs with no group (queued before it was fair) join the
/// group `""` (answers how many), and `in_app` says a workflow of this app runs them, so a job due wakes the app.
pub async fn adopt(db: &dyn SqlGateway, queue: &str, in_app: bool) -> Result<u64, BlokError> {
    let mut list = vec![statement(
        "UPDATE blok_dispatch SET grp = '', order_ms = COALESCE(order_ms, created_at_ms)
         WHERE id IN (SELECT id FROM blok_dispatch
             WHERE queue = $1 AND status = 'pending' AND grp IS NULL LIMIT 5000)",
        vec![json!(queue)],
    )];
    if in_app {
        list.push(statement(
            "INSERT INTO blok_queue_limits (queue, level, grp, slot, in_app)
             VALUES ($1, 0, '', '', 1)
             ON CONFLICT (queue, level, grp, slot) DO UPDATE SET in_app = 1
             WHERE blok_queue_limits.in_app <> 1",
            vec![json!(queue)],
        ));
    }
    let done = db.run(&list).await?;
    Ok(done.first().map_or(0, |r| r.rows_affected))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn waiting(slot: &str, n: i64, also: &[&str]) -> Vec<Waiting> {
        (0..n)
            .map(|i| Waiting {
                id: format!("{slot}-{i}"),
                slot: slot.to_owned(),
                order_ms: i,
                also: also.iter().map(ToString::to_string).collect(),
            })
            .collect()
    }

    fn picked(jobs: &[Vec<Waiting>], share: usize, limits: &Limits, load: &mut Load) -> String {
        choose("g", jobs.concat(), share, limits, load, |_| 0).join(" ")
    }

    #[test]
    fn slots_take_turns_however_long_their_backlogs() {
        let jobs = vec![
            waiting("a", 9, &[]),
            waiting("b", 2, &[]),
            waiting("c", 1, &[]),
        ];
        let mut load = Load::default();
        let got = picked(&jobs, 6, &Limits::default(), &mut load);
        assert_eq!(got, "a-0 b-0 c-0 a-1 b-1 a-2");
        // A slot that already runs two waits until the others catch up.
        let mut load = Load::default();
        load.add("a", &[], 2);
        let jobs = vec![waiting("a", 9, &[]), waiting("b", 9, &[])];
        assert_eq!(
            picked(&jobs, 3, &Limits::default(), &mut load),
            "b-0 b-1 a-0"
        );
    }

    #[test]
    fn a_lane_a_key_and_an_extra_slot_each_hold_their_limit() {
        let mut limits = Limits::default();
        let at = |slot: &str| ("g".to_owned(), slot.to_owned());
        let (total, each) = (Some(3), Some(2));
        limits.lanes.insert(at("mail"), Limit { total, each });
        limits.keys.insert(
            at("mail\u{1f}vip"),
            Limit {
                total: Some(3),
                each: None,
            },
        );
        let jobs = |key: &str| waiting(&slot("mail", Some(key)), 9, &[]);
        let run =
            |jobs: Vec<Vec<Waiting>>, share| picked(&jobs, share, &limits, &mut Load::default());
        assert_eq!(run(vec![jobs("x")], 9).split(' ').count(), 2);
        assert_eq!(run(vec![jobs("vip")], 9).split(' ').count(), 3);
        assert_eq!(run(vec![jobs("x"), jobs("y")], 9).split(' ').count(), 3);
        // Jobs of another lane that also need a place in `mail` count there too.
        let mut load = Load::default();
        let both = vec![waiting("sms", 9, &["mail\u{1f}x"]), jobs("y")];
        picked(&both, 9, &limits, &mut load);
        assert_eq!((load.of_lane("mail"), load.running), (3, 3));
        assert!(load.of_slot("mail\u{1f}x") <= 2);
    }
}
