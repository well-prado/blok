//! What the runs of an app do, as they do it, for the Studio's live view (BLOK-436). A run nobody
//! watches costs one atomic read a step: a watcher says which run or workflow it looks at, on every
//! replica, and for a while each step of those is told as it starts and ends.
//!
//! It is news, not the record: no value, only names, times and error codes, and the journal and
//! the trace stay the truth. Each process numbers what it tells, so whoever listens knows when
//! something is missing and reads the run again.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use blok_domain::BlokError;
use blok_domain::error::CODE_WORKFLOW_SUSPENDED;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::kv::{KvOp, KvStore};

/// The channel replicas tell each other on; the realtime rooms of the app never see it.
pub const LIVE_CHANNEL: &str = "blok:live";
/// How long a watch lasts unless renewed: a page that reloads finds what it missed.
pub const LIVE_WATCH: Duration = Duration::from_secs(45);
/// The news kept for a listener that comes back.
const KEPT: usize = 5_000;
/// The news one message to the other replicas carries, to fit a `NOTIFY`.
const BATCH: usize = 20;
/// The news waiting to be sent; past it the newest are lost, and their numbers tell.
const MAX_WAITING: usize = 10_000;

/// What happened to a step or, with no `path`, to the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveState {
    Running,
    Succeeded,
    Failed,
    /// The run is suspended at a wait.
    Waiting,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LiveNews {
    pub run_id: String,
    /// The run's own workflow, also for a step of one it calls.
    pub workflow: String,
    /// The step's path in the run; none for the run itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node: Option<String>,
    pub state: LiveState,
    pub at_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// News with its number in the process that told it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Numbered {
    pub origin: String,
    pub seq: u64,
    pub news: LiveNews,
}

/// The last number heard of each process: where a listener is. It travels as the `id` of an SSE
/// event, `a:12,b:7`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveCursor(BTreeMap<String, u64>);

impl LiveCursor {
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let one = |part: &str| {
            let (origin, seq) = part.rsplit_once(':')?;
            Some((origin.to_owned(), seq.parse().ok()?))
        };
        text.split(',').map(one).collect::<Option<_>>().map(Self)
    }

    /// Moves on to `next`; false when numbers between the two never came.
    pub fn take(&mut self, next: &Numbered) -> bool {
        let last = self.0.insert(next.origin.clone(), next.seq);
        next.seq == last.unwrap_or(0) + 1
    }

    /// Whether a listener here heard something since `start`, and all that came before it.
    fn is_past(&self, start: &Self) -> bool {
        self != start && start.0.iter().all(|(o, seq)| self.0.get(o) >= Some(seq))
    }

    fn has(&self, news: &Numbered) -> bool {
        self.0.get(&news.origin).is_some_and(|seq| *seq >= news.seq)
    }
}

impl std::fmt::Display for LiveCursor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (index, (origin, seq)) in self.0.iter().enumerate() {
            let comma = if index == 0 { "" } else { "," };
            write!(f, "{comma}{origin}:{seq}")?;
        }
        Ok(())
    }
}

/// What a listener starts with.
#[derive(Debug)]
pub struct Listening {
    pub inbox: broadcast::Receiver<Arc<Numbered>>,
    /// Where it is now, `missed` included.
    pub cursor: LiveCursor,
    /// What was told since the cursor it came back with; `None`: some of it is gone, or it came
    /// for the first time, so it reads the run.
    pub missed: Option<Vec<Arc<Numbered>>>,
}

struct Watch {
    until: Instant,
    /// What was heard when it began, renewals aside: before it nobody told of the topic.
    start: LiveCursor,
}

#[derive(Default)]
struct State {
    /// By `run:<id>` and `workflow:<id>`.
    watched: BTreeMap<String, Watch>,
    kept: VecDeque<Arc<Numbered>>,
    /// The highest number heard of each process.
    heard: LiveCursor,
    seq: u64,
    waiting: VecDeque<Value>,
    sending: bool,
    replicas: Option<Arc<dyn KvStore>>,
}

/// The live news of one process.
pub struct Live {
    state: Mutex<State>,
    /// When the last watch ends, in ms since `born`; 0 for none.
    until: AtomicU64,
    born: Instant,
    origin: String,
    told: broadcast::Sender<Arc<Numbered>>,
}

impl std::fmt::Debug for Live {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Live")
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

impl Default for Live {
    fn default() -> Self {
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        let nanos = since.map_or(0, |d| d.as_nanos());
        Self {
            state: Mutex::default(),
            until: AtomicU64::new(0),
            born: Instant::now(),
            origin: format!("{:x}-{nanos:x}", std::process::id()),
            told: broadcast::Sender::new(1_024),
        }
    }
}

impl Live {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> u64 {
        u64::try_from(self.born.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Tells and hears the other replicas through `store`. Without one, news stay in the process.
    pub fn connect(&self, store: Arc<dyn KvStore>) {
        self.state().replicas = Some(store);
    }

    /// Whether anybody watches anything: what a run nobody looks at pays.
    #[must_use]
    pub fn on(&self) -> bool {
        let until = self.until.load(Ordering::Relaxed);
        until != 0 && self.now() < until
    }

    /// Asks every replica to tell what happens in `topic` (`run:<id>`, `workflow:<id>`) for the
    /// next [`LIVE_WATCH`]. Called again while somebody looks.
    pub fn watch(self: &Arc<Self>, topic: &str) {
        self.mark(topic);
        if self.state().replicas.is_some() {
            self.send(json!({ "watch": topic }));
        }
    }

    fn mark(&self, topic: &str) {
        let watch = u64::try_from(LIVE_WATCH.as_millis()).unwrap_or(u64::MAX);
        let mut state = self.state();
        let now = Instant::now();
        state.watched.retain(|_, watch| watch.until > now);
        let start = state.heard.clone();
        let until = now + LIVE_WATCH;
        let entry = state.watched.entry(topic.to_owned());
        entry.or_insert(Watch { until, start }).until = until;
        self.until.store(self.now() + watch, Ordering::Relaxed);
    }

    /// Tells `news` when its run or its workflow is watched.
    pub fn tell(self: &Arc<Self>, news: LiveNews) {
        if !self.on() {
            return;
        }
        let mut state = self.state();
        let now = Instant::now();
        let topics = [
            format!("run:{}", news.run_id),
            format!("workflow:{}", news.workflow),
        ];
        if !topics.iter().any(|topic| {
            state
                .watched
                .get(topic)
                .is_some_and(|watch| watch.until > now)
        }) {
            return;
        }
        state.seq += 1;
        let numbered = Numbered {
            origin: self.origin.clone(),
            seq: state.seq,
            news,
        };
        let replicas = state.replicas.is_some();
        let message = replicas.then(|| json!({ "told": numbered }));
        self.keep(&mut state, numbered);
        drop(state);
        if let Some(message) = message {
            self.send(message);
        }
    }

    /// Keeps the news and hands it to who listens, under one lock: no listener sees it twice.
    fn keep(&self, state: &mut State, numbered: Numbered) {
        if state.heard.has(&numbered) {
            return;
        }
        state.heard.take(&numbered);
        let numbered = Arc::new(numbered);
        if state.kept.len() >= KEPT {
            state.kept.pop_front();
        }
        state.kept.push_back(Arc::clone(&numbered));
        let _nobody = self.told.send(numbered);
    }

    /// A message of another replica, or this one's own coming back.
    pub fn receive(&self, message: &Value) {
        let Some(parts) = message.as_array() else {
            return;
        };
        for part in parts {
            if let Some(topic) = part["watch"].as_str() {
                self.mark(topic);
            } else if let Ok(told) = Numbered::deserialize(&part["told"]) {
                self.keep(&mut self.state(), told);
            }
        }
    }

    /// Starts listening, from `cursor` when it is still known here and `topic` was watched ever
    /// since: what happens while nobody watches is not told, and no number says so.
    #[must_use]
    pub fn listen(&self, topic: &str, cursor: Option<LiveCursor>) -> Listening {
        let state = self.state();
        let inbox = self.told.subscribe();
        let watch = state.watched.get(topic);
        let cursor = cursor.filter(|at| watch.is_some_and(|watch| at.is_past(&watch.start)));
        let missed = cursor.and_then(|mut cursor| {
            let mut missed = Vec::new();
            for news in &state.kept {
                if !cursor.has(news) {
                    if !cursor.take(news) {
                        return None;
                    }
                    missed.push(Arc::clone(news));
                }
            }
            (cursor == state.heard).then_some(missed)
        });
        Listening {
            inbox,
            cursor: state.heard.clone(),
            missed,
        }
    }

    /// Hands `message` to the one task that sends, in order, without making the caller wait.
    fn send(self: &Arc<Self>, message: Value) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let mut state = self.state();
        if state.waiting.len() >= MAX_WAITING {
            return;
        }
        state.waiting.push_back(message);
        if std::mem::replace(&mut state.sending, true) {
            return;
        }
        drop(state);
        let this = Arc::clone(self);
        runtime.spawn(async move {
            while let Some((store, batch)) = this.next_batch() {
                let payload = Value::Array(batch);
                let channel = LIVE_CHANNEL.to_owned();
                // One that fails is lost: the numbers tell the listeners, who read the run again.
                let _lost = store.call(KvOp::Publish { channel, payload }).await;
            }
        });
    }

    fn next_batch(&self) -> Option<(Arc<dyn KvStore>, Vec<Value>)> {
        let mut state = self.state();
        let count = state.waiting.len().min(BATCH);
        let batch: Vec<Value> = state.waiting.drain(..count).collect();
        let next = state.replicas.clone().filter(|_| count > 0);
        state.sending = next.is_some();
        next.map(|store| (store, batch))
    }
}

static LIVE: LazyLock<Arc<Live>> = LazyLock::new(Arc::default);

/// This process's live news: every engine and server of the process shares them.
pub fn live() -> &'static Arc<Live> {
    &LIVE
}

/// What the news of a step or a run are about, taken before the work moves its options away.
pub(crate) struct Subject {
    run_id: Option<String>,
    workflow: String,
}

impl Subject {
    pub(crate) const fn new(run_id: Option<String>, workflow: String) -> Self {
        Self { run_id, workflow }
    }

    pub(crate) fn tell(&self, path: Option<&str>, node: Option<&str>, state: LiveState) {
        self.send(path, node, state, None, None);
    }

    /// How it ended; a run that only suspended is waiting.
    pub(crate) fn ended(
        &self,
        path: Option<&str>,
        node: Option<&str>,
        ms: f64,
        error: Option<&BlokError>,
    ) {
        let code = error.map(|error| error.code.as_str());
        let state = match code {
            None => LiveState::Succeeded,
            Some(CODE_WORKFLOW_SUSPENDED) => LiveState::Waiting,
            Some(_) => LiveState::Failed,
        };
        let code = code.filter(|_| state == LiveState::Failed);
        self.send(path, node, state, Some(ms), code.map(str::to_owned));
    }

    fn send(
        &self,
        path: Option<&str>,
        node: Option<&str>,
        state: LiveState,
        duration_ms: Option<f64>,
        error: Option<String>,
    ) {
        let (Some(run_id), true) = (&self.run_id, live().on()) else {
            return;
        };
        let since = SystemTime::now().duration_since(UNIX_EPOCH);
        live().tell(LiveNews {
            run_id: run_id.clone(),
            workflow: self.workflow.clone(),
            path: path.map(str::to_owned),
            node: node.map(str::to_owned),
            state,
            at_ms: since.map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
            duration_ms,
            error,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn news(run: &str) -> LiveNews {
        LiveNews {
            run_id: run.to_owned(),
            workflow: "workflows/w@1".to_owned(),
            path: Some("a".to_owned()),
            node: None,
            state: LiveState::Running,
            at_ms: 1,
            duration_ms: None,
            error: None,
        }
    }

    fn told(origin: &str, seq: u64) -> Value {
        json!([{ "told": { "origin": origin, "seq": seq, "news": news("r") } }])
    }

    #[test]
    fn only_what_is_watched_is_told() {
        let live = Arc::new(Live::default());
        let mut here = live.listen("run:r1", None);
        live.tell(news("r1"));
        live.watch("run:r1");
        live.tell(news("r2"));
        assert!(here.inbox.try_recv().is_err());
        live.tell(news("r1"));
        assert_eq!(here.inbox.try_recv().map(|n| n.seq).ok(), Some(1));
        live.watch("workflow:workflows/w@1");
        live.tell(news("r2"));
        assert_eq!(here.inbox.try_recv().map(|n| n.seq).ok(), Some(2));
    }

    #[test]
    fn a_listener_that_comes_back_gets_what_it_missed_once() {
        let live = Live::default();
        live.receive(&json!([{ "watch": "run:r" }]));
        live.receive(&told("a", 1));
        let first = live.listen("run:r", None);
        assert!(first.missed.is_none());
        for (origin, seq) in [("b", 1), ("a", 2), ("a", 2), ("b", 2)] {
            live.receive(&told(origin, seq));
        }
        let cursor = LiveCursor::parse(&first.cursor.to_string());
        assert_eq!(cursor.as_ref(), Some(&first.cursor));
        let back = live.listen("run:r", cursor);
        let numbers = |n: &Arc<Numbered>| (n.origin.clone(), n.seq);
        let missed: Vec<_> = back.missed.iter().flatten().map(numbers).collect();
        let expected = [("b", 1), ("a", 2), ("b", 2)];
        assert_eq!(missed, expected.map(|(o, s)| (o.to_owned(), s)));
        assert_eq!(back.cursor.to_string(), "a:2,b:2");
    }

    #[test]
    fn news_that_never_came_are_noticed() {
        let live = Live::default();
        live.receive(&json!([{ "watch": "run:r" }]));
        live.receive(&told("a", 1));
        let cursor = live.listen("run:r", None).cursor;
        let again = || live.listen("run:r", Some(cursor.clone())).missed;
        assert!(again().is_some());
        // The watch lapsed for a while, and began again.
        live.state().watched.clear();
        assert!(again().is_none());
        live.receive(&json!([{ "watch": "run:r" }]));
        assert!(again().is_none());
        live.state().watched.clear();
        live.receive(&told("a", 3));
        assert!(again().is_none());
        // Another process, which never heard of where this listener was.
        assert!(
            Live::default()
                .listen("run:r", Some(cursor))
                .missed
                .is_none()
        );
        assert!(LiveCursor::parse("nonsense").is_none());
    }
}
