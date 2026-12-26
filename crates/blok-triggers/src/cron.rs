//! Distributed Cron scheduler powered by `blok_domain::cron` + `ConcurrencyLeaseStore`.
//!
//! Uses a distributed lease keyed by `(cron, "<workflow_id>:<fire_ms>")` with `limit = 1`
//! so multi-replica clusters never double-fire the same scheduled tick; the key is in
//! milliseconds, so a six-field schedule (`*/15 * * * * *`) gets one lease per second it names. With a mark store, each
//! job keeps the last tick it handled (`blok.cron/<workflow_id>`): a tick due while every replica
//! was down fires once when one comes back, and a job seen for the first time fires nothing past.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use blok_domain::{
    BlokError, ClockChange, Schedule, next_run, parse_schedule, parse_time_zone, previous_run,
};
use blok_engine::{
    CallOptions, Clock, ConcurrencyLeaseStore, Engine, MetadataRecord, StudioMetadataStore, freeze,
};
use chrono::{DateTime, SecondsFormat, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

/// Registered cron job binding a schedule (five fields, or six with seconds) to a workflow.
#[derive(Debug, Clone)]
pub struct CronJob {
    pub workflow_id: String,
    pub schedule: Schedule,
    pub timezone: Tz,
    pub body: Value,
    pub lease_ms: u64,
}

impl CronJob {
    pub fn parse(
        workflow_id: impl Into<String>,
        schedule_expr: &str,
        timezone: Option<&str>,
        body: Option<Value>,
        lease_ms: u64,
    ) -> Result<Self, BlokError> {
        let wf = workflow_id.into();
        let schedule = parse_schedule(schedule_expr)
            .map_err(|e| BlokError::invalid_input(e.to_string(), &wf))?;
        let tz = parse_time_zone(timezone.unwrap_or("UTC"))
            .map_err(|e| BlokError::invalid_input(e.to_string(), &wf))?;
        Ok(Self {
            workflow_id: wf,
            schedule,
            timezone: tz,
            body: body.unwrap_or_else(|| json!({})),
            lease_ms,
        })
    }

    /// The id of the run its tick at `fire_ms` starts.
    pub fn run_id(workflow_id: &str, fire_ms: u64) -> String {
        format!("cron:{workflow_id}:{fire_ms}")
    }

    /// The first `count` times it fires after `after_ms`; fewer when the schedule names no more.
    pub fn next_runs(&self, after_ms: u64, count: usize) -> Vec<u64> {
        let mut at = ms_to_utc(after_ms);
        let mut runs = Vec::new();
        while runs.len() < count
            && let Ok(next) = next_run(&self.schedule, at, self.timezone.name())
            && let Ok(ms) = u64::try_from(next.timestamp_millis())
        {
            runs.push(ms);
            at = next;
        }
        runs
    }

    /// The last time it was to fire, at `now_ms` or before.
    pub fn last_due(&self, now_ms: u64) -> Option<u64> {
        let before = ms_to_utc(now_ms.saturating_add(1));
        let zone = self.timezone.name();
        let due = previous_run(&self.schedule, before, zone, ClockChange::Wall).ok()?;
        u64::try_from(due.timestamp_millis()).ok()
    }

    /// A time on the schedule's own clock, in RFC 3339.
    pub fn local_time(&self, at_ms: u64) -> String {
        let local = ms_to_utc(at_ms).with_timezone(&self.timezone);
        local.to_rfc3339_opts(SecondsFormat::Secs, true)
    }
}

/// Outcome of evaluating a single cron job during a scheduler tick.
#[derive(Debug)]
pub enum CronTickOutcome {
    Executed {
        workflow_id: String,
        fire_at_ms: u64,
        result: Result<Value, BlokError>,
    },
    SkippedLeaseHeld {
        workflow_id: String,
        fire_at_ms: u64,
    },
}

/// Distributed cron runner coordinating schedule ticks across replicas via `ConcurrencyLeaseStore`.
pub struct CronScheduler {
    engine: Arc<Engine>,
    leases: Arc<dyn ConcurrencyLeaseStore>,
    clock: Arc<dyn Clock>,
    owner_id: String,
    jobs: Vec<CronJob>,
    marks: Option<Arc<dyn StudioMetadataStore>>,
    /// When this scheduler was made: where a job without a mark starts.
    born_ms: u64,
    /// The last tick each job handled here, as read from or written to `marks`.
    seen: Mutex<HashMap<String, u64>>,
    /// The thaw `seen` was read after.
    thaws: AtomicU64,
}

pub use blok_engine::CRON_MARKS;
/// Downtime longer than this catches up from this far back.
const CATCH_UP_MS: u64 = 366 * 24 * 3_600_000;

impl std::fmt::Debug for CronScheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CronScheduler")
            .field("owner_id", &self.owner_id)
            .field("jobs", &self.jobs.len())
            .finish_non_exhaustive()
    }
}

impl CronScheduler {
    pub fn new(
        engine: Arc<Engine>,
        leases: Arc<dyn ConcurrencyLeaseStore>,
        clock: Arc<dyn Clock>,
        owner_id: impl Into<String>,
        jobs: Vec<CronJob>,
    ) -> Self {
        Self {
            born_ms: clock.now_ms(),
            engine,
            leases,
            clock,
            owner_id: owner_id.into(),
            jobs,
            marks: None,
            seen: Mutex::new(HashMap::new()),
            thaws: AtomicU64::new(freeze().thaws()),
        }
    }

    /// Keeps each job's last handled tick in `marks`, so [`Self::tick`] survives restarts.
    #[must_use]
    pub fn with_marks(mut self, marks: Arc<dyn StudioMetadataStore>) -> Self {
        self.marks = Some(marks);
        self
    }

    /// Fires, for each job, its latest tick due since the last one handled (once, however long
    /// the cluster was down). A job without a mark starts when this scheduler was made. A store
    /// error leaves the mark where it was, so the next tick tries again.
    pub async fn tick(&self, now_ms: u64) -> Result<Vec<CronTickOutcome>, BlokError> {
        // Other replicas moved the marks while this process was frozen (BLOK-241).
        let thaws = freeze().thaws();
        if self.marks.is_some() && self.thaws.swap(thaws, Ordering::AcqRel) != thaws {
            self.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
        }
        let mut outcomes = Vec::new();
        for job in &self.jobs {
            if self.engine.is_paused(&job.workflow_id).await {
                // Read again after the pause, which leaves it at its end.
                self.seen
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&job.workflow_id);
                continue;
            }
            let since = self.mark(job, now_ms).await?;
            if let Some(fire_ms) = latest_fire(job, since, now_ms) {
                outcomes.push(self.fire(job, fire_ms, now_ms).await?);
            }
        }
        Ok(outcomes)
    }

    /// Evaluates every job for firings strictly inside `(window_start_ms, window_end_ms]`
    /// and executes each firing at most once across all replicas sharing `leases`.
    pub async fn tick_window(
        &self,
        window_start_ms: u64,
        window_end_ms: u64,
    ) -> Result<Vec<CronTickOutcome>, BlokError> {
        let start_dt = ms_to_utc(window_start_ms);
        let now_ms = self.clock.now_ms();
        let mut outcomes = Vec::new();

        for job in &self.jobs {
            let Ok(next_dt) = next_run(&job.schedule, start_dt, job.timezone.name()) else {
                continue;
            };
            let fire_ms = u64::try_from(next_dt.timestamp_millis()).unwrap_or(0);
            if fire_ms > window_end_ms {
                continue;
            }
            outcomes.push(self.fire(job, fire_ms, now_ms).await?);
        }
        Ok(outcomes)
    }

    /// Runs `job`'s tick at `fire_ms` unless another replica holds it; its mark moves first, so
    /// a replica that dies mid-run leaves the run (durable runs resume) and never a second one.
    async fn fire(
        &self,
        job: &CronJob,
        fire_ms: u64,
        now_ms: u64,
    ) -> Result<CronTickOutcome, BlokError> {
        let lease_key = format!("{}:{fire_ms}", job.workflow_id);
        let acquired = self
            .leases
            .acquire("cron", &lease_key, 1, &self.owner_id, job.lease_ms, now_ms)
            .await?;
        if !acquired {
            self.remember(&job.workflow_id, fire_ms);
            return Ok(CronTickOutcome::SkippedLeaseHeld {
                workflow_id: job.workflow_id.clone(),
                fire_at_ms: fire_ms,
            });
        }
        if let Err(err) = self.save_mark(job, fire_ms, now_ms).await {
            self.leases
                .release("cron", &lease_key, &self.owner_id)
                .await?;
            return Err(err);
        }
        let payload = json!({
            "body": job.body,
            "params": {
                "scheduledAtMs": fire_ms,
                "timezone": job.timezone.name(),
            }
        });
        let opts = CallOptions {
            run_id: Some(CronJob::run_id(&job.workflow_id, fire_ms)),
            started_by: Some("cron"),
            ..CallOptions::default()
        };
        let result = self
            .engine
            .call_with_options(&job.workflow_id, payload, opts)
            .await;
        Ok(CronTickOutcome::Executed {
            workflow_id: job.workflow_id.clone(),
            fire_at_ms: fire_ms,
            result,
        })
    }

    /// The last tick `job` handled: remembered here, else stored, else (a new job) the moment
    /// this scheduler was made, which its first tick may come after.
    async fn mark(&self, job: &CronJob, now_ms: u64) -> Result<u64, BlokError> {
        let cached = self
            .seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&job.workflow_id)
            .copied();
        if let Some(at) = cached {
            return Ok(at);
        }
        let stored = match &self.marks {
            Some(marks) => marks
                .get(CRON_MARKS, &job.workflow_id)
                .await?
                .and_then(|r| r.value["throughMs"].as_u64()),
            None => None,
        };
        let at = if let Some(at) = stored {
            at
        } else {
            let at = self.born_ms.min(now_ms);
            self.save_mark(job, at, now_ms).await?;
            at
        };
        self.remember(&job.workflow_id, at);
        Ok(at)
    }

    async fn save_mark(&self, job: &CronJob, at: u64, now_ms: u64) -> Result<(), BlokError> {
        if let Some(marks) = &self.marks {
            let record = MetadataRecord {
                namespace: CRON_MARKS.to_owned(),
                key: job.workflow_id.clone(),
                value: json!({ "throughMs": at }),
                updated_at_ms: now_ms,
            };
            marks.put(&record).await?;
        }
        self.remember(&job.workflow_id, at);
        Ok(())
    }

    fn remember(&self, workflow_id: &str, at: u64) {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let mark = seen.entry(workflow_id.to_owned()).or_insert(at);
        *mark = (*mark).max(at);
    }
}

/// How far back [`latest_fire`] looks, widening only while it finds no tick: a schedule that
/// fires every second walks an hour at most, not the year a long downtime may span.
const LOOK_BACK_MS: [u64; 4] = [3_600_000, 86_400_000, 32 * 86_400_000, CATCH_UP_MS];

/// The last tick of `job` in `(since, now_ms]`, if any.
fn latest_fire(job: &CronJob, since: u64, now_ms: u64) -> Option<u64> {
    for back in LOOK_BACK_MS {
        let from = since.max(now_ms.saturating_sub(back));
        if let Some(found) = last_between(job, from, now_ms) {
            return Some(found);
        }
        if from == since {
            return None;
        }
    }
    None
}

/// The last tick of `job` in `(from, now_ms]`, walking each one.
fn last_between(job: &CronJob, from: u64, now_ms: u64) -> Option<u64> {
    let mut after = ms_to_utc(from);
    let mut last = None;
    while let Ok(next) = next_run(&job.schedule, after, job.timezone.name()) {
        let fire_ms = u64::try_from(next.timestamp_millis()).ok()?;
        if fire_ms > now_ms {
            break;
        }
        last = Some(fire_ms);
        after = next;
    }
    last
}

fn ms_to_utc(ms: u64) -> DateTime<Utc> {
    let signed = i64::try_from(ms).unwrap_or(i64::MAX);
    Utc.timestamp_millis_opt(signed)
        .single()
        .unwrap_or(DateTime::UNIX_EPOCH)
}
