//! What a `#[workflow]` body is written with. The body never runs (the engine runs the graph
//! the macro lowers it to), so these only carry types: a step's future never resolves.
use std::future::{IntoFuture, Pending, pending};
use std::marker::PhantomData;

use crate::node::Node;

/// What a workflow returns: its result, or the error that ended it.
pub type Flow<T> = Result<T, FlowError>;

/// The error that ends a workflow.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlowError {
    pub code: String,
}

/// A step's error, as `.on_error(|error| ..)` sees it (`${error.code}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StepError {
    pub code: String,
    pub message: String,
    pub node: String,
}

impl From<StepError> for FlowError {
    fn from(error: StepError) -> Self {
        Self { code: error.code }
    }
}

/// The request that started the run: `request.body`, `request.params`, `request.query`.
#[derive(Debug, Clone)]
pub struct Request<B, P = (), Q = ()> {
    pub body: B,
    pub params: P,
    pub query: Q,
}

/// The authenticated caller (`auth = "required"`): `auth.subject`, its roles and scopes.
#[derive(Debug, Clone)]
pub struct Auth {
    pub subject: String,
    pub roles: Vec<String>,
    pub scopes: Vec<String>,
}

/// What a wait for an event gets: the signal's payload and when it came (ms).
#[derive(Debug, Clone)]
pub struct Signal<T> {
    pub payload: T,
    pub at: i64,
}

macro_rules! awaits {
    ($name:ident<$t:ident> => $out:ty) => {
        impl<$t> IntoFuture for $name<$t> {
            type Output = Result<$out, StepError>;
            type IntoFuture = Pending<Self::Output>;
            fn into_future(self) -> Self::IntoFuture {
                pending()
            }
        }
    };
}

/// A step of the workflow: `step(node, Input { .. }).await?` is the node's output.
#[derive(Debug)]
pub struct Step<T>(PhantomData<fn() -> T>);
awaits!(Step<T> => T);

impl<T> Step<T> {
    /// Steps that undo this one when a later step fails the run: `.undo(|out| step(..))`.
    #[must_use]
    pub fn undo<R>(self, _steps: impl FnOnce(T) -> R) -> Self {
        self
    }

    /// Steps that run when this one fails, before the error goes on: `.on_error(|error| ..)`.
    #[must_use]
    pub fn on_error<R>(self, _steps: impl FnOnce(StepError) -> R) -> Self {
        self
    }

    /// At most this many retries of the step's retryable errors in a durable run (the step's
    /// `"retries"`): `.retries(0)` fails the run on its first error.
    #[must_use]
    pub fn retries(self, _times: u32) -> Self {
        self
    }

    /// The host stores no value of this step (its `"neverStore"`, ADR 0083).
    #[must_use]
    pub fn never_store(self) -> Self {
        self
    }
}

/// Runs `node` with `input`.
pub fn step<N: Node>(_node: N, _input: N::Input) -> Step<N::Output> {
    Step(PhantomData)
}

/// A wait for the event `name` (`POST /__blok/api/runs/:id/signals/:name`).
#[derive(Debug)]
pub struct WaitFor<T>(PhantomData<fn() -> T>);
awaits!(WaitFor<T> => Signal<T>);

impl<T> WaitFor<T> {
    /// Fails the wait with `wait_timeout` if no signal comes in time (`"15m"`).
    #[must_use]
    pub fn timeout(self, _after: &str) -> Self {
        self
    }
}

pub fn wait_for<T>(_name: &str) -> WaitFor<T> {
    WaitFor(PhantomData)
}

/// A durable pause (`"1d"`): the run sleeps in the journal, not in memory.
#[derive(Debug)]
pub struct Sleep<T = ()>(PhantomData<fn() -> T>);
awaits!(Sleep<T> => T);

pub fn sleep(_duration: &str) -> Sleep {
    Sleep(PhantomData)
}

/// Ends the run with an error code the trigger maps (`errors(payment_failed = 402)`).
#[derive(Debug)]
pub struct Fail;

pub fn fail(_code: &str) -> Fail {
    Fail
}
