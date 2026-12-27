//! `serve` on Postgres leaves its database alone while the app has nothing to do (BLOK-480, ADR
//! 0078), so one that suspends when unused (Neon) does. `BLOK_DB_REST` is how long a rest lasts at
//! most before the workers look again (default `1h`), or `off`.

use std::sync::Arc;
use std::time::Duration;

use blok_domain::{BlokError, Workflow, parse_duration_ms};
use blok_engine::studio_asks::StudioAsks;
use blok_engine::{freeze, rest};
use blok_store_sql::SqlStore;
use blok_triggers::cron::CronJob;
use chrono::Utc;

use super::frozen::next_cron_ms;

/// How long the database goes unused before the process looks whether it may rest.
const QUIET: Duration = Duration::from_secs(30);
/// How long before work falls due a rest ends: the database may take a moment to start.
const EARLY_MS: u64 = 2_000;
/// A rest shorter than this saves nothing.
const WORTH_MS: u64 = 60_000;
/// How long between two looks at the clock during a rest: a suspended machine's timers stand still.
const CLOCK_EVERY: Duration = Duration::from_secs(30);
const DEFAULT_MAX_MS: u64 = 3_600_000;

/// Stops when dropped.
#[derive(Default)]
pub(crate) struct RestTasks(Vec<tokio::task::JoinHandle<()>>);

impl Drop for RestTasks {
    fn drop(&mut self) {
        self.0.iter().for_each(tokio::task::JoinHandle::abort);
    }
}

/// `BLOK_DB_REST`; `None` is `off`.
fn longest(raw: Option<&str>) -> Result<Option<u64>, BlokError> {
    match raw.map(str::trim) {
        None | Some("") => Ok(Some(DEFAULT_MAX_MS)),
        Some("off") => Ok(None),
        Some(raw) => match parse_duration_ms(raw) {
            Ok(ms) if ms >= WORTH_MS => Ok(Some(ms)),
            _ => Err(BlokError::invalid_input(
                format!(
                    "BLOK_DB_REST must be \"off\" or a duration of 1m or more, like \"1h\", not \"{raw}\""
                ),
                "cli.serve",
            )),
        },
    }
}

/// Starts looking for moments to rest, for a server that `listens` on Postgres. One without workers
/// also tells the workers elsewhere that the database is in use, by `BLOK_WORKERS_URL` (BLOK-491);
/// with no such address it leaves a mark that keeps them from resting.
pub(crate) async fn start(
    sql: &Arc<SqlStore>,
    listens: bool,
    workflows: &[(String, Workflow)],
    workers: bool,
    crons: Vec<CronJob>,
) -> Result<RestTasks, BlokError> {
    let longest = longest(std::env::var("BLOK_DB_REST").ok().as_deref())?;
    let mut tasks = RestTasks::default();
    if !listens {
        return Ok(tasks);
    }
    if !workers {
        match super::workers_notice::Teller::from_env()? {
            Some(teller) => tasks.0.push(teller.spawn(Arc::clone(sql))),
            None => sql.say_no_workers().await?,
        }
    }
    let queue =
        |(_, wf): &(String, Workflow)| Some(wf.trigger.as_ref()?.queue.as_ref()?.name.clone());
    let queues = workers.then(|| workflows.iter().filter_map(queue).collect());
    if let Some(max_ms) = longest {
        let keeper = Keeper {
            sql: Arc::clone(sql),
            queues,
            crons,
            max_ms,
        };
        tasks.0.push(tokio::spawn(keeper.run()));
    }
    Ok(tasks)
}

struct Keeper {
    sql: Arc<SqlStore>,
    /// The queues the workers here serve; `None` without workers.
    queues: Option<Vec<String>>,
    crons: Vec<CronJob>,
    max_ms: u64,
}

impl Keeper {
    async fn run(self) {
        let mut said = false;
        loop {
            quiet().await;
            let seen = rest().uses();
            let Some(until) = self.until().await else {
                tokio::time::sleep(QUIET).await;
                continue;
            };
            // Studio still finds this app: what it asks ends the rest.
            let here = super::studio_asks::here_until(self.queues.is_some(), until + WORTH_MS);
            let said_so = self.sql.app_is_here(&here);
            if let Some(Err(err)) = rest().looking(freeze().unless_lost(said_so)).await {
                eprintln!("[blok] Studio was not told of the rest: {}", err.message);
            }
            if freeze().is_busy() || !rest().begin(seen) {
                continue;
            }
            if !std::mem::replace(&mut said, true) {
                eprintln!(
                    "blok: nothing to do, so the database is left alone until there is (BLOK_DB_REST=off keeps asking it)"
                );
            }
            tokio::select! {
                () = clock_reaches(until) => rest().wake(),
                () = rest().over() => {},
            }
        }
    }

    /// Until when this process may rest, if it may now.
    async fn until(&self) -> Option<u64> {
        let look = self.sql.rest_look(self.queues.as_deref());
        let look = match rest().looking(freeze().unless_lost(look)).await? {
            Ok(look) => look,
            Err(err) => {
                eprintln!(
                    "[blok] looking whether the database may rest failed: {}",
                    err.message
                );
                return None;
            }
        };
        let now = now_ms();
        let due = [look.next_due_ms, next_cron_ms(&self.crons, Utc::now())];
        let due = due.into_iter().flatten().min();
        let until = due.map_or(u64::MAX, |at| at.saturating_sub(EARLY_MS));
        let until = until.min(now + self.max_ms);
        (look.alone && until >= now + WORTH_MS).then_some(until)
    }
}

/// Returns once the database went unused for [`QUIET`] and nothing is under way.
async fn quiet() {
    loop {
        let left = QUIET.saturating_sub(rest().unused_for());
        if left.is_zero() && !freeze().is_busy() {
            return;
        }
        tokio::time::sleep(left.max(Duration::from_millis(50))).await;
    }
}

/// Returns once the clock says `at_ms`, also after the machine was suspended past it.
pub(super) async fn clock_reaches(at_ms: u64) {
    loop {
        let left = Duration::from_millis(at_ms.saturating_sub(now_ms()));
        if left.is_zero() {
            return;
        }
        tokio::time::sleep(left.min(CLOCK_EVERY)).await;
    }
}

fn now_ms() -> u64 {
    u64::try_from(Utc::now().timestamp_millis()).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_longest_rest_is_a_duration_or_off() {
        let of = |raw| longest(raw).map_err(|e| e.code);
        assert_eq!(of(None).ok(), Some(Some(3_600_000)));
        assert_eq!(of(Some(" off ")).ok(), Some(None));
        assert_eq!(of(Some("6h")).ok(), Some(Some(21_600_000)));
        assert!(of(Some("5s")).is_err() && of(Some("no")).is_err());
    }
}
