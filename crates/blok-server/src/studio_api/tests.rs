//! The project's tests as Studio runs them under `blokctl dev` (BLOK-445): `blokctl` starts itself
//! with `--live`, so an answer here is the terminal's, line by line.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use blok_domain::BlokError;
use serde::Serialize;
use serde_json::{Value, json};
use tokio::sync::watch;

/// What to run.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum What {
    /// `blokctl test`: the cases of nodes and workflows.
    Cases { only: Vec<String> },
    /// `blokctl test --properties`: the cases, and each property on inputs made for it.
    Properties {
        only: Vec<String>,
        seed: Option<u64>,
        cases: Option<u32>,
    },
    /// `blokctl test --faults`: one workflow, under everything that can go wrong.
    #[serde(rename_all = "camelCase")]
    Faults {
        workflow: String,
        /// Who is signed in.
        auth: Option<String>,
        /// Where the request comes from.
        from: Value,
        /// Never told: it may hold what somebody sent.
        #[serde(skip)]
        input: Value,
    },
    /// `blokctl prove`.
    Proofs { only: Vec<String> },
}

pub trait ProjectTests: Send + Sync {
    /// The test files, what each last said, and the nodes without one.
    fn known(&self) -> Result<Value, BlokError>;
    /// Starts one, unless another still runs.
    fn start(&self, what: What) -> Result<Arc<TestJob>, BlokError>;
    /// The ones of this `blokctl dev`, the newest first.
    fn jobs(&self) -> Vec<Arc<TestJob>>;
}

/// One run of tests: what it told so far.
pub struct TestJob {
    pub id: String,
    pub what: What,
    pub started_at_ms: i64,
    heard: Mutex<Heard>,
    /// How many lines there are.
    told: watch::Sender<usize>,
    stop: watch::Sender<bool>,
}

#[derive(Default)]
struct Heard {
    lines: Vec<Value>,
    ended_at_ms: Option<i64>,
}

impl std::fmt::Debug for TestJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestJob")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl TestJob {
    pub fn new(id: String, what: What, started_at_ms: i64) -> Self {
        Self {
            id,
            what,
            started_at_ms,
            heard: Mutex::default(),
            told: watch::Sender::new(0),
            stop: watch::Sender::new(false),
        }
    }

    fn heard(&self) -> MutexGuard<'_, Heard> {
        self.heard.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes one line of the run; nothing after its `end`.
    pub fn hear(&self, line: Value, now_ms: i64) {
        let count = {
            let mut heard = self.heard();
            if heard.ended_at_ms.is_some() {
                return;
            }
            if line["event"] == "end" {
                heard.ended_at_ms = Some(now_ms);
            }
            heard.lines.push(line);
            heard.lines.len()
        };
        self.told.send_replace(count);
    }

    pub fn has_ended(&self) -> bool {
        self.heard().ended_at_ms.is_some()
    }

    /// Asks it to stop; its `end` comes once it did.
    pub fn cancel(&self) {
        self.stop.send_replace(true);
    }

    /// Tells when somebody asked it to stop.
    pub fn stopping(&self) -> watch::Receiver<bool> {
        self.stop.subscribe()
    }

    /// Tells when there are new lines.
    pub fn news(&self) -> watch::Receiver<usize> {
        self.told.subscribe()
    }

    /// The lines after the first `seen`.
    pub fn after(&self, seen: usize) -> Vec<Value> {
        self.heard().lines.iter().skip(seen).cloned().collect()
    }

    /// How it stands, without its lines.
    pub fn summary(&self) -> Value {
        let heard = self.heard();
        let last = heard.lines.last().filter(|_| heard.ended_at_ms.is_some());
        let state = match last {
            None => "running",
            Some(end) if end["ok"] == true => "passed",
            Some(end) if end["code"] == CANCELLED => "cancelled",
            // Without a report it could not run at all.
            Some(end) if end["report"].is_null() => "error",
            Some(_) => "failed",
        };
        let results = heard.lines.iter().filter_map(ok_of);
        let (passed, failed): (Vec<bool>, Vec<bool>) = results.partition(|ok| *ok);
        // Faults know how many they are only after the run without one.
        let total = heard.lines.iter().find_map(|line| line["total"].as_u64());
        json!({
            "id": self.id, "what": self.what, "state": state,
            "startedAtMs": self.started_at_ms, "endedAtMs": heard.ended_at_ms,
            "passed": passed.len(), "failed": failed.len(), "total": total,
            "lines": heard.lines.len(),
        })
    }
}

/// The code of the `end` of a run somebody stopped.
pub const CANCELLED: &str = "cancelled";

/// Whether what a line tells went well; `None` when it tells no result.
fn ok_of(line: &Value) -> Option<bool> {
    match line["event"].as_str()? {
        "case" => line["case"]["ok"].as_bool(),
        "proof" => line["proof"]["ok"].as_bool(),
        "fault" => line["outcome"]["problems"].as_array().map(Vec::is_empty),
        _ => None,
    }
}
