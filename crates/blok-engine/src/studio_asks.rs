//! What a Studio in a process of its own asks the app to do (BLOK-453). An action is a row in the
//! app's database: it outlives the Studio that asked and the app that died doing it, and only one
//! process of the app takes it.

use async_trait::async_trait;
use blok_domain::BlokError;

/// How long the app may be away before nobody does what was asked: a click must not act an hour
/// later, when whoever clicked has given up.
pub const ASK_GOOD_FOR_MS: u64 = 60_000;
/// How long an app holds what it took unless it says it is still at it.
pub const ASK_LEASE_MS: u64 = 30_000;
/// An ask whose app died this often is not done again: it may be what kills it.
pub const ASK_TRIES: u32 = 3;
/// How often an app says it is there, and how long it is believed after that.
pub const APP_SAYS_EVERY_MS: u64 = 30_000;
pub const APP_BELIEVED_MS: u64 = 90_000;

/// Who asks when nobody does: the alert rules, which must not keep an idle app's database awake
/// (ADR 0078).
pub const BY_ALERTS: &str = "blok:alerts";

/// One request of Studio's API for the app to answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudioAsk {
    /// The id of its line in the record of actions.
    pub id: String,
    pub at_ms: u64,
    /// Nobody takes it after this.
    pub until_ms: u64,
    pub who: String,
    pub method: String,
    /// The path and query as asked.
    pub uri: String,
    pub idempotency_key: Option<String>,
    pub body: String,
    /// Whether doing it twice does the same as once, so it is done again when the app died at it.
    pub again: bool,
    /// Which app answers; `None`: any with workers.
    pub for_app: Option<String>,
    /// How many times an app took it, this one included.
    pub tries: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StudioAnswer {
    pub status: u16,
    pub content_type: String,
    pub body: String,
}

/// Where an ask is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AskState {
    Waiting,
    Taken,
    Answered(StudioAnswer),
    /// There is no such ask.
    Gone,
}

/// One process of the app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppHere {
    pub instance: String,
    /// Whether it runs `--workers`, and so does what Studio asks.
    pub workers: bool,
    /// It is believed to be there until then.
    pub until_ms: u64,
}

/// The asks and the app's processes, in the app's database.
#[async_trait]
pub trait StudioAsks: Send + Sync {
    async fn add_ask(&self, ask: &StudioAsk) -> Result<(), BlokError>;
    /// Whether there is any ask at all, a look that costs next to nothing.
    async fn any_ask(&self) -> Result<bool, BlokError>;
    /// The oldest ask `app` may do, now its own for [`ASK_LEASE_MS`]: one nobody took, or one whose
    /// app stopped saying it was at it. After [`ASK_TRIES`] it is given once more, to be answered.
    async fn take_ask(&self, app: &AppHere, now_ms: u64) -> Result<Option<StudioAsk>, BlokError>;
    /// Says `instance` is still at it; false when another took it.
    async fn keep_ask(&self, id: &str, instance: &str, now_ms: u64) -> Result<bool, BlokError>;
    /// False when another took it: that one answers.
    async fn answer_ask(
        &self,
        id: &str,
        instance: &str,
        answer: &StudioAnswer,
    ) -> Result<bool, BlokError>;
    async fn ask_state(&self, id: &str) -> Result<AskState, BlokError>;
    /// Takes an ask back while nobody took it. False: an app has it, or it is gone.
    async fn take_back_ask(&self, id: &str) -> Result<bool, BlokError>;
    /// Drops an ask whose answer was read.
    async fn forget_ask(&self, id: &str) -> Result<(), BlokError>;
    /// Drops the asks nobody took in time, and names them.
    async fn drop_late_asks(&self, now_ms: u64) -> Result<Vec<String>, BlokError>;
    async fn app_is_here(&self, app: &AppHere) -> Result<(), BlokError>;
    async fn app_left(&self, instance: &str) -> Result<(), BlokError>;
    /// The app's processes believed to be there.
    async fn apps(&self, now_ms: u64) -> Result<Vec<AppHere>, BlokError>;
}
