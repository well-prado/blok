//! `queue/enqueue@1`: the system node that puts a job on a queue through the project database
//! (`ctx.sql`), so inside a `transaction` block the job commits or rolls back with the rest. A job
//! may wait (`delay` or `runAt`), and its id defaults to the calling step, so a replay of that
//! step never enqueues twice.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::{BlokError, JsonSchema, NodeContract, parse_duration_ms, parse_rfc3339_ms};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::SystemDeps;
use crate::context::NodeContext;
use crate::fair_queue::{is_name, slot};
use crate::ports::{Clock, NodeHandler, SqlStatement};
use crate::run_trace::next_worker_id;

pub const ID: &str = "queue/enqueue@1";

/// The longest id made of a run and a step as they are.
const LONGEST_OWN_ID: usize = 200;

/// Extra places of a fair queue one job may need.
const MAX_ALSO: usize = 4;

// A null parameter binds as text on Postgres, so the nullable columns are cast.
const INSERT: &str = "INSERT INTO blok_dispatch
    (id, queue, payload_json, status, claimed_by, lease_until_ms, attempts, created_at_ms, run_after_ms,
     priority, expires_at_ms, max_attempts, grp, slot, pool, order_ms, also_json)
    VALUES ($1, $2, $3, 'pending', NULL, NULL, 0, $4, CAST($5 AS BIGINT),
     $6, CAST($7 AS BIGINT), CAST($8 AS BIGINT),
     COALESCE(CAST($9 AS TEXT), CASE WHEN EXISTS (SELECT 1 FROM blok_queue_limits
        WHERE queue = $2) THEN '' END),
     $10, $11, $12, CAST($13 AS TEXT))
    ON CONFLICT (id) DO NOTHING";

/// The fields that place a job in a fair queue (ADR 0063).
const PLACE: [&str; 6] = ["group", "lane", "key", "pool", "orderAt", "also"];

/// Input `{queue, payload?, id?, delay? | runAt?, priority?, ttl?, maxAttempts?}`; output
/// `{jobId, enqueued}`, `enqueued` false when a job with that id was already there. `priority`
/// (0 to 9, higher first), `ttl` and `maxAttempts` are read by a queue whose trigger sets
/// `deadLetter` (ADR 0051). `group`, `lane`, `key`, `pool`, `orderAt` and `also` place the job in a
/// fair queue (ADR 0063); so does a queue that has limits, whatever its jobs say.
pub fn contract() -> NodeContract {
    let text = || JsonSchema::kind("string");
    let bounded = |min: i32, max: i32| {
        let mut schema = JsonSchema::kind("integer");
        schema.minimum = Some(f64::from(min));
        schema.maximum = Some(f64::from(max));
        schema
    };
    let slot = JsonSchema::object(
        BTreeMap::from([("lane".to_owned(), text()), ("key".to_owned(), text())]),
        vec!["lane".to_owned()],
    )
    .closed();
    let input = JsonSchema::object(
        BTreeMap::from([
            ("queue".to_owned(), text()),
            ("payload".to_owned(), JsonSchema::any()),
            ("id".to_owned(), text()),
            ("delay".to_owned(), text()),
            ("runAt".to_owned(), text()),
            ("priority".to_owned(), bounded(0, 9)),
            ("ttl".to_owned(), text()),
            ("maxAttempts".to_owned(), bounded(1, 1_000)),
            ("group".to_owned(), text()),
            ("lane".to_owned(), text()),
            ("key".to_owned(), text()),
            ("pool".to_owned(), text()),
            ("orderAt".to_owned(), order_at()),
            ("also".to_owned(), JsonSchema::array(slot)),
        ]),
        vec!["queue".to_owned()],
    )
    .closed();
    let output = JsonSchema::object(
        BTreeMap::from([
            ("jobId".to_owned(), text()),
            ("enqueued".to_owned(), JsonSchema::kind("boolean")),
        ]),
        vec!["jobId".to_owned(), "enqueued".to_owned()],
    )
    .closed();
    let mut contract = NodeContract::new(ID, input, output);
    contract.effects = vec!["db".to_owned()];
    contract
}

/// Milliseconds since 1970, or an RFC 3339 time.
fn order_at() -> JsonSchema {
    let mut schema = JsonSchema::any();
    schema.any_of = Some(vec![
        JsonSchema::kind("integer"),
        JsonSchema::kind("string"),
    ]);
    schema
}

/// The id of a job that names none: its step's own. The run of a job has the job's id in its own,
/// so a job that queues the next one would have a longer id each time; a long one is its hash.
fn own_id(run: &str, step: &str) -> String {
    let id = format!("{run}:{step}");
    if id.len() <= LONGEST_OWN_ID {
        return id;
    }
    let digest = Sha256::digest(id.as_bytes());
    digest.iter().fold("job-".to_owned(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    })
}

/// Where a job waits in a fair queue.
struct Place {
    /// `None` when the input places it nowhere.
    group: Option<String>,
    slot: String,
    pool: String,
    order_ms: i64,
    also: Option<String>,
}

impl Place {
    fn read(input: &Value, now: i64) -> Result<Self, String> {
        let given = |field: &str| input.get(field).filter(|v| !v.is_null());
        let name = |from: &Value, field: &str| -> Result<Option<String>, String> {
            let name = from.get(field).and_then(Value::as_str);
            match name.filter(|name| !is_name(name)) {
                Some(_) => Err(format!(
                    "\"{field}\" must be a name of at most 512 characters."
                )),
                None => Ok(name.map(ToOwned::to_owned)),
            }
        };
        let fair = PLACE.iter().any(|field| given(field).is_some());
        if fair && given("priority").is_some() {
            return Err(
                "A job of a fair queue has no \"priority\": \"orderAt\" says its place.".to_owned(),
            );
        }
        let order_ms = match given("orderAt") {
            None => now,
            Some(Value::String(at)) => i64::try_from(parse_rfc3339_ms(at)?).unwrap_or(i64::MAX),
            Some(at) => at
                .as_i64()
                .ok_or("\"orderAt\" is a time in ms or RFC 3339.")?,
        };
        let slot_of = |from: &Value| -> Result<String, String> {
            let lane = name(from, "lane")?.unwrap_or_default();
            Ok(slot(&lane, name(from, "key")?.as_deref()))
        };
        let also: Vec<String> = given("also")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .map(slot_of)
            .collect::<Result<_, _>>()?;
        if also.len() > MAX_ALSO {
            return Err(format!("\"also\" takes at most {MAX_ALSO} places."));
        }
        Ok(Self {
            group: name(input, "group")?.or_else(|| fair.then(String::new)),
            slot: slot_of(input)?,
            pool: name(input, "pool")?.unwrap_or_default(),
            order_ms,
            also: (!also.is_empty()).then(|| json!(also).to_string()),
        })
    }
}

/// Registered when the engine lends the project database (`ctx.sql`).
pub(crate) fn handler(deps: &SystemDeps) -> Option<Arc<dyn NodeHandler>> {
    deps.sql.as_ref()?;
    Some(Arc::new(EnqueueNode {
        contract: contract(),
        clock: Arc::clone(&deps.clock),
    }))
}

struct EnqueueNode {
    contract: NodeContract,
    clock: Arc<dyn Clock>,
}

#[async_trait]
impl NodeHandler for EnqueueNode {
    fn contract(&self) -> &NodeContract {
        &self.contract
    }

    async fn run(&self, input: Value, ctx: &NodeContext) -> Result<Value, BlokError> {
        let bad = |msg: String| BlokError::invalid_input(msg, ID);
        let text = |field: &str| input.get(field).and_then(Value::as_str);
        let queue = text("queue").map(str::trim).unwrap_or_default();
        if queue.is_empty() {
            return Err(bad("\"queue\" names no queue.".to_owned()));
        }
        let now = self.clock.now_ms();
        let run_after = match (text("delay"), text("runAt")) {
            (Some(_), Some(_)) => {
                return Err(bad("Give \"delay\" or \"runAt\", not both.".to_owned()));
            }
            (Some(delay), None) => Some(now.saturating_add(parse_duration_ms(delay).map_err(bad)?)),
            (None, Some(at)) => Some(parse_rfc3339_ms(at).map_err(bad)?),
            (None, None) => None,
        };
        let place = Place::read(&input, crate::stdlib_db::now(now)).map_err(bad)?;
        let expires_at = text("ttl")
            .map(|ttl| parse_duration_ms(ttl).map(|ms| now.saturating_add(ms)))
            .transpose()
            .map_err(bad)?;
        let number = |field: &str| input.get(field).and_then(Value::as_i64);
        let id = match (text("id"), &ctx.run_id, &ctx.step_key) {
            (Some(id), _, _) => id.to_owned(),
            (None, Some(run), Some(step)) => own_id(run, step),
            _ => format!("job-{}", next_worker_id()),
        };
        let Some(db) = &ctx.sql else {
            let msg = "queue/enqueue@1 needs the project database (serve --db, or dev).";
            return Err(BlokError::invalid_input(msg, ID));
        };
        let payload = input.get("payload").cloned().unwrap_or_else(|| json!({}));
        let statement = SqlStatement {
            sql: INSERT.to_owned(),
            params: vec![
                json!(id),
                json!(queue),
                json!(payload.to_string()),
                json!(now),
                run_after.map_or(Value::Null, |ms| json!(ms)),
                json!(number("priority").unwrap_or(0)),
                expires_at.map_or(Value::Null, |ms| json!(ms)),
                number("maxAttempts").map_or(Value::Null, |n| json!(n)),
                json!(place.group),
                json!(place.slot),
                json!(place.pool),
                json!(place.order_ms),
                json!(place.also),
            ],
            expect: None,
        };
        let done = db.run(std::slice::from_ref(&statement)).await?;
        let enqueued = done.first().is_some_and(|r| r.rows_affected > 0);
        // The database wakes the queue's workers once the job is committed (CLOUD-36).
        Ok(json!({ "jobId": id, "enqueued": enqueued }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_job_that_queues_the_next_one_never_grows_its_id() {
        assert_eq!(own_id("run-1", "next"), "run-1:next");
        let mut ids = std::collections::BTreeSet::new();
        let mut id = "first".to_owned();
        for _ in 0..500 {
            id = own_id(&format!("job:{id}"), "next");
            assert!(id.len() <= LONGEST_OWN_ID, "{id}");
            assert!(ids.insert(id.clone()), "the id came back: {id}");
        }
        // The same step names the same job on a replay.
        let run = "r".repeat(300);
        assert_eq!(own_id(&run, "next"), own_id(&run, "next"));
    }
}
