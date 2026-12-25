//! The pieces of an answer a node writes while it works (`ctx.write`, ADR 0071), on their way to
//! the caller. Each step they pass on the way out says, with its `stream`, what it makes of them.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use blok_domain::{
    BlokError, ErrorCategory, Lookup, NodeContract, Scope, StepStream, eval_condition, render_json,
    render_string, validate_and_apply_defaults,
};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, watch};

/// The error of a step whose caller left while it wrote its answer.
pub const CODE_CLIENT_CLOSED: &str = "client_closed";

/// How many pieces wait for a slow caller before the node waits too.
const WAITING: usize = 64;

/// A caller that takes nothing for this long is taken for gone, so its run does not hang on it.
const PATIENCE: Duration = Duration::from_secs(30);

/// The caller's end: the pieces as they come, and how the answer begins.
#[derive(Debug)]
pub struct Pieces {
    rx: mpsc::Receiver<Value>,
    opening: Arc<OnceLock<Map<String, Value>>>,
}

impl Pieces {
    /// The next piece; `None` once the run ended and every piece was taken.
    pub async fn next(&mut self) -> Option<Value> {
        self.rx.recv().await
    }

    /// The next piece, when it is already here.
    pub fn ready(&mut self) -> Option<Value> {
        self.rx.try_recv().ok()
    }

    /// The `$http` fields (status, headers) the workflow's `response` gave when its first
    /// streaming step began.
    #[must_use]
    pub fn opening(&self) -> Option<&Map<String, Value>> {
        self.opening.get()
    }
}

#[derive(Debug)]
struct Root {
    tx: mpsc::Sender<Value>,
    opening: Arc<OnceLock<Map<String, Value>>>,
    sent: AtomicBool,
    /// Raised when the caller took nothing for `PATIENCE`.
    stalled: watch::Sender<bool>,
}

/// One step on the way out: its `stream`, over what it could read.
#[derive(Debug)]
struct Hop {
    stream: StepStream,
    scope: Scope,
    workflow: String,
    outer: StreamOut,
}

#[derive(Debug, Clone)]
enum To {
    Caller(Arc<Root>),
    Step(Arc<Hop>),
}

/// Where the pieces of a call go.
#[derive(Debug, Clone)]
pub struct StreamOut(To);

impl StreamOut {
    /// The way out of one run, and its caller's end.
    #[must_use]
    pub fn new() -> (Self, Pieces) {
        let (tx, rx) = mpsc::channel(WAITING);
        let opening = Arc::new(OnceLock::new());
        let root = Root {
            tx,
            opening: Arc::clone(&opening),
            sent: AtomicBool::new(false),
            stalled: watch::Sender::new(false),
        };
        let pieces = Pieces { rx, opening };
        (Self(To::Caller(Arc::new(root))), pieces)
    }

    /// The way out of a step with a `stream`, inside a call whose pieces go to `self`.
    pub(crate) fn through(&self, stream: &StepStream, scope: &Scope, workflow: &str) -> Self {
        Self(To::Step(Arc::new(Hop {
            stream: stream.clone(),
            scope: scope.child(),
            workflow: workflow.to_owned(),
            outer: self.clone(),
        })))
    }

    fn root(&self) -> &Root {
        let mut at = self;
        loop {
            match &at.0 {
                To::Caller(root) => return root,
                To::Step(hop) => at = &hop.outer,
            }
        }
    }

    /// How the answer begins, unless a step before said it.
    pub(crate) fn open(&self, http: Map<String, Value>) {
        let _ = self.root().opening.set(http);
    }

    pub(crate) fn opened(&self) -> bool {
        self.root().opening.get().is_some()
    }

    /// Whether a piece already left: from then on nothing that wrote may run again.
    pub(crate) fn sent(&self) -> bool {
        self.root().sent.load(Ordering::SeqCst)
    }

    /// Waits until the caller is gone.
    pub(crate) async fn gone(&self) {
        let root = self.root();
        let mut stalled = root.stalled.subscribe();
        tokio::select! {
            () = root.tx.closed() => {}
            _ = stalled.wait_for(|gone| *gone) => {}
        }
    }

    /// What `piece` is once every step on the way out made its event of it; `None` when one of
    /// them keeps it back.
    fn shaped(&self, mut piece: Value) -> Result<Option<Value>, BlokError> {
        let mut at = self;
        let mut inner = false;
        while let To::Step(hop) = &at.0 {
            if inner {
                piece = piece.get_mut("data").map_or(Value::Null, Value::take);
            }
            match hop.event(piece)? {
                Some(event) => piece = event,
                None => return Ok(None),
            }
            inner = true;
            at = &hop.outer;
        }
        Ok(Some(piece))
    }

    async fn send(&self, piece: Value) -> Result<(), BlokError> {
        let Some(event) = self.shaped(piece)? else {
            return Ok(());
        };
        let root = self.root();
        root.sent.store(true, Ordering::SeqCst);
        match root.tx.send_timeout(event, PATIENCE).await {
            Ok(()) => Ok(()),
            Err(why) => {
                if matches!(why, mpsc::error::SendTimeoutError::Timeout(_)) {
                    root.stalled.send_replace(true);
                }
                Err(client_closed("engine"))
            }
        }
    }
}

impl Hop {
    /// The event this step makes of a piece: `{ data, event?, id? }`.
    fn event(&self, piece: Value) -> Result<Option<Value>, BlokError> {
        let mut scope = self.scope.child();
        let whole = self.stream.data.is_none().then(|| piece.clone());
        scope.set("chunk", piece);
        let id = self.workflow.as_str();
        if let Some(cond) = &self.stream.condition
            && !eval_condition(cond, &scope, id)?
        {
            return Ok(None);
        }
        let data = match (&self.stream.data, whole) {
            (Some(template), _) => present(render_json(template, &scope, id)?).unwrap_or_default(),
            (None, whole) => whole.unwrap_or_default(),
        };
        let mut event = json!({ "data": data });
        for (name, template) in [("event", &self.stream.event), ("id", &self.stream.id)] {
            if let Some(template) = template
                && let Some(value) = present(render_string(template, &scope, id)?)
            {
                event[name] = value;
            }
        }
        Ok(Some(event))
    }
}

fn present(found: Lookup) -> Option<Value> {
    match found {
        Lookup::Present(value) if !value.is_null() => Some(value),
        _ => None,
    }
}

pub(crate) fn client_closed(node: &str) -> BlokError {
    let why = "The caller left before the answer was complete.";
    BlokError::new(CODE_CLIENT_CLOSED, why, node, ErrorCategory::Cancelled).with_retryable(false)
}

/// `ctx.write`: hands a piece on, for one call of a node whose contract has `writes`.
#[derive(Debug)]
pub struct PieceWriter {
    to: StreamOut,
    contract: Arc<NodeContract>,
    /// Why a piece could not go out: the call fails with it, whatever its handler makes of it.
    failed: Mutex<Option<BlokError>>,
}

impl PieceWriter {
    /// The writer of a call, when the node declares `writes` and somebody listens.
    pub(crate) fn lent(contract: &Arc<NodeContract>, to: Option<&StreamOut>) -> Option<Arc<Self>> {
        contract.writes.as_ref()?;
        Some(Arc::new(Self {
            to: to?.clone(),
            contract: Arc::clone(contract),
            failed: Mutex::new(None),
        }))
    }

    /// Sends one piece on, and returns once there is room for the next.
    pub async fn write(&self, piece: Value) -> Result<(), BlokError> {
        let sent = match self.checked(piece) {
            Ok(piece) => self.to.send(piece).await,
            Err(err) => Err(err),
        };
        if let Err(err) = &sent {
            let mut failed = self.failed.lock().unwrap_or_else(PoisonError::into_inner);
            failed.get_or_insert_with(|| err.clone());
        }
        sent
    }

    fn checked(&self, piece: Value) -> Result<Value, BlokError> {
        let Some(schema) = &self.contract.writes else {
            return Ok(piece);
        };
        validate_and_apply_defaults(schema, piece).map_err(|why| {
            let why = format!("A piece it wrote does not fit its contract's \"writes\": {why}");
            BlokError::invalid_output(why, &self.contract.id)
        })
    }

    /// Runs the handler until it ends or its caller leaves. Once a piece is out no error is worth
    /// a retry: the caller would get the beginning twice.
    pub(crate) async fn watch<F>(&self, handler: F) -> Result<Value, BlokError>
    where
        F: Future<Output = Result<Value, BlokError>> + Send,
    {
        let ended = tokio::select! {
            biased;
            ended = handler => ended,
            () = self.to.gone() => Err(client_closed(&self.contract.id)),
        };
        let failed = self
            .failed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        failed.map_or(ended, Err)
    }
}
