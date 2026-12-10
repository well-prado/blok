//! Distributed Cron scheduler powered by `blok_domain::cron` + `ConcurrencyLeaseStore`.
//!
//! Uses a distributed lease keyed by `(cron, "<workflow_id>:<fire_ms>")` with `limit = 1`
//! so multi-replica clusters never double-fire the same scheduled tick.

use std::sync::Arc;

use blok_domain::{BlokError, Schedule, next_run, parse_schedule, parse_time_zone};
use blok_engine::{CallOptions, Clock, ConcurrencyLeaseStore, Engine};
use chrono::{DateTime, TimeZone, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};

/// Registered cron job binding a 5-field schedule to a workflow.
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
}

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
            engine,
            leases,
            clock,
            owner_id: owner_id.into(),
            jobs,
        }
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
            let lease_key = format!("{}:{fire_ms}", job.workflow_id);
            let acquired = self
                .leases
                .acquire("cron", &lease_key, 1, &self.owner_id, job.lease_ms, now_ms)
                .await?;
            if !acquired {
                outcomes.push(CronTickOutcome::SkippedLeaseHeld {
                    workflow_id: job.workflow_id.clone(),
                    fire_at_ms: fire_ms,
                });
                continue;
            }
            let payload = json!({
                "body": job.body,
                "params": {
                    "scheduledAtMs": fire_ms,
                    "timezone": job.timezone.name(),
                }
            });
            let opts = CallOptions {
                run_id: Some(format!("cron:{}:{fire_ms}", job.workflow_id)),
                ..CallOptions::default()
            };
            let result = self
                .engine
                .call_with_options(&job.workflow_id, payload, opts)
                .await;
            outcomes.push(CronTickOutcome::Executed {
                workflow_id: job.workflow_id.clone(),
                fire_at_ms: fire_ms,
                result,
            });
        }
        Ok(outcomes)
    }
}

fn ms_to_utc(ms: u64) -> DateTime<Utc> {
    let signed = i64::try_from(ms).unwrap_or(i64::MAX);
    Utc.timestamp_millis_opt(signed)
        .single()
        .unwrap_or(DateTime::UNIX_EPOCH)
}
