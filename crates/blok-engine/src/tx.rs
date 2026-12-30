//! A workflow `transaction` block as one database transaction (ADR 0027).
//!
//! The engine opens the block's transaction and every `ctx.sql` list its steps make joins it.
//! The journal writes of those steps (outputs, undos, events) wait in the block and commit with
//! its database writes, under a marker row that says the block committed: after a crash the
//! block is either whole in the journal, and replays from it, or absent, and runs again whole.
//! A durable step that writes the database runs the same way outside a block, as a block of one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use blok_domain::never_store::never_stored;
use blok_domain::{
    BlokError, CODE_LEASE_LOST, DB_READ, DB_TOUCH, ErrorCategory, NodeContract, UnitKind,
};
use serde_json::Value;

use crate::context::CallOptions;
use crate::deferred::DeferredJournal;
use crate::layers::{Next, StepCall, StepFailure, StepLayer, StepOutcome, without_input};
use crate::made_up::{MadeUp, changes};
use crate::nodes::write;
use crate::ports::{
    BlockJournal, CODE_WRITE_OUTCOME_UNKNOWN, Clock, Fence, RunEvent, RunEventKind, RunJournal,
    SqlGateway, SqlResult, SqlStatement, SqlTransaction, outcome_unknown,
};

/// The journal key of a block's commit marker, after the block's own prefix.
pub(crate) const COMMITTED: &str = "__committed";
/// Appended to a step's key for the error of a step that failed inside a committed block.
const FAILED: &str = "#error";

/// The transaction block a step runs in: open (its transaction holds the writes) or, when it
/// committed before a crash, replayed from the journal.
#[derive(Clone)]
pub struct TxBlock {
    open: Option<Arc<OpenBlock>>,
    /// Set once what the block wrote is committed; the fault kit reads it.
    landed: Arc<AtomicBool>,
}

pub(crate) struct OpenBlock {
    pub(crate) tx: Arc<dyn SqlTransaction>,
    held: Mutex<BlockJournal>,
}

impl std::fmt::Debug for TxBlock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mode = if self.open.is_some() {
            "open"
        } else {
            "replay"
        };
        f.debug_tuple("TxBlock").field(&mode).finish()
    }
}

impl TxBlock {
    pub(crate) fn open(tx: Arc<dyn SqlTransaction>) -> Self {
        let held = Mutex::new(BlockJournal::default());
        Self {
            open: Some(Arc::new(OpenBlock { tx, held })),
            landed: Arc::default(),
        }
    }

    pub(crate) fn replay() -> Self {
        Self {
            open: None,
            landed: Arc::new(AtomicBool::new(true)),
        }
    }

    pub(crate) fn land(&self) {
        self.landed.store(true, Ordering::SeqCst);
    }

    /// Whether the block committed, once it did.
    pub(crate) fn landed(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.landed)
    }

    /// The running block, whose journal writes wait for its commit; none on a replay.
    pub(crate) fn running(&self) -> Option<&OpenBlock> {
        self.open.as_deref()
    }
}

impl OpenBlock {
    fn held(&self) -> std::sync::MutexGuard<'_, BlockJournal> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn hold_step(&self, key: String, output: Value) {
        self.held().steps.push((key, output));
    }

    pub(crate) fn hold_undo(&self, key: &str, payload: &Value) {
        self.held().undos.push((key.to_owned(), payload.clone()));
    }

    pub(crate) fn hold_event(&self, event: RunEvent) {
        self.held().events.push(event);
    }

    /// Whether no step of the block ended yet.
    pub(crate) fn is_new(&self) -> bool {
        self.held().steps.is_empty()
    }

    /// What the block's commit writes, under `marker`.
    pub(crate) fn take(&self, marker: String) -> BlockJournal {
        let held = std::mem::take(&mut *self.held());
        BlockJournal {
            marker: (marker, Value::Bool(true)),
            ..held
        }
    }
}

/// A step's key in the run's journal, as the journal layer writes it.
fn step_key(options: &CallOptions) -> Option<String> {
    let key = options.key.as_ref()?;
    Some(match &options.step_key_prefix {
        Some(prefix) => format!("{prefix}:{key}"),
        None => key.clone(),
    })
}

/// A step's output as its journal row holds it.
fn stored(output: &Value, never: bool) -> Value {
    if never {
        never_stored(output)
    } else {
        output.clone()
    }
}

/// A step's error as its journal row holds it.
fn stored_error(error: &BlokError, never: bool) -> Value {
    let error = if never {
        error.clone().into_private().to_store()
    } else {
        error.to_store()
    };
    serde_json::to_value(error).unwrap_or(Value::Null)
}

fn failure(error: BlokError) -> StepFailure {
    StepFailure { error, attempts: 0 }
}

/// Before the journal layer: inside a block, refuses a node whose effects a rollback cannot
/// undo, and journals the step itself (the journal layer, without the fence, stands aside).
/// Outside a block, a durable step that writes the database runs as a block of its own.
pub(crate) struct TxStepLayer {
    pub(crate) journal: Option<Arc<DeferredJournal>>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) db: Option<Arc<dyn SqlGateway>>,
    /// The database is also the journal's store: only then can a step's writes and its journal
    /// row commit together.
    pub(crate) journal_in_tx: bool,
    /// `db/write@1` is the engine's own node, which runs one list of `ctx.sql` and nothing after.
    pub(crate) native_write: bool,
}

/// A run whose one change is one commit, run without the journal (ADR 0059): whether that commit
/// is behind, so the run is never started again after it.
#[derive(Debug, Clone, Default)]
pub struct OneCommit {
    committed: Arc<AtomicBool>,
    made_up: Option<MadeUp>,
}

impl OneCommit {
    pub(crate) fn of(made_up: Option<MadeUp>) -> Self {
        Self {
            committed: Arc::default(),
            made_up,
        }
    }

    pub(crate) fn committed(&self) -> bool {
        self.committed.load(Ordering::SeqCst)
    }

    fn done(&self) {
        self.committed.store(true, Ordering::SeqCst);
        if let Some(run) = &self.made_up {
            run.note_claimed();
        }
    }

    /// Whether something else must land with the run's write, so it needs a transaction around it.
    fn has_claim(&self) -> bool {
        self.made_up.as_ref().is_some_and(MadeUp::has_claim)
    }

    /// Commits the run's transaction.
    pub(crate) async fn commit(&self, tx: &Arc<dyn SqlTransaction>) -> Result<(), BlokError> {
        if let Some(run) = &self.made_up {
            run.claim_in(tx).await?;
        }
        tx.commit(None).await.map_err(known_outcome)?;
        self.done();
        Ok(())
    }
}

/// An error that leaves open whether the write landed, as one nothing retries: no journal can
/// tell, and running again could write twice.
fn known_outcome(err: BlokError) -> BlokError {
    if !outcome_unknown(&err) {
        return err;
    }
    let message = format!(
        "The database went away while it committed, so the write may or may not be stored. \
         Check before sending it again, or send it with an Idempotency-Key. {}",
        err.message
    );
    BlokError::new(
        CODE_WRITE_OUTCOME_UNKNOWN,
        message,
        err.node,
        ErrorCategory::Dependency,
    )
    .with_retryable(false)
}

#[async_trait]
impl StepLayer for TxStepLayer {
    fn applies(&self, req: &StepCall) -> bool {
        req.options.transaction.is_some() || writes_db(req)
    }

    async fn call(&self, mut req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let Some(block) = req.options.transaction.clone() else {
            return match (&self.journal, &self.db) {
                (Some(journal), Some(db)) if self.journal_in_tx && writes_alone(&req) => {
                    self.lone_step(journal, db, req, next).await
                }
                (_, Some(db)) if writes_db(&req) => match req.options.one_commit.clone() {
                    Some(once)
                        if self.native_write
                            && req.handler.contract().id == write::ID
                            && !once.has_claim() =>
                    {
                        write_once(&once, req, next).await
                    }
                    Some(once) => call_as_step(db, req, next, &once).await,
                    None if req.options.as_step => {
                        call_as_step(db, req, next, &OneCommit::default()).await
                    }
                    None => next.run(req).await,
                },
                _ => next.run(req).await,
            };
        };
        let contract = req.handler.contract();
        if let Some(effect) = contract
            .effects
            .iter()
            .find(|e| !["db", DB_READ, DB_TOUCH].contains(&e.as_str()))
        {
            return Err(failure(BlokError::new(
                "transaction_effect",
                format!(
                    "{} declares effect \"{effect}\", which a transaction block cannot roll back.",
                    contract.id
                ),
                &contract.id,
                ErrorCategory::Configuration,
            )));
        }
        let (Some(fence), Some(key)) = (req.options.fence.take(), step_key(&req.options)) else {
            return next.run(req).await;
        };
        match block.running() {
            Some(open) => self.held(open, &fence, key, req, next).await,
            None => self.replayed(&fence, &key).await,
        }
    }
}

impl TxStepLayer {
    /// Runs the step; its output (or its error, which a replay gives back) and its events wait
    /// for the block's commit.
    async fn held(
        &self,
        open: &OpenBlock,
        fence: &Fence,
        key: String,
        req: StepCall,
        next: Next<'_>,
    ) -> Result<StepOutcome, StepFailure> {
        if let Some(ended) = without_input(&req) {
            if let Ok(passed) = &ended {
                open.hold_step(key, passed.output.clone());
            }
            return ended;
        }
        let never = req.options.never_store;
        let contract = req.handler.contract();
        let changes = contract.kind == UnitKind::Node && contract.changes_state();
        let event = |kind, detail| RunEvent {
            run_id: fence.run_id.clone(),
            generation: fence.generation,
            step_key: key.clone(),
            kind,
            at_ms: self.clock.now_ms(),
            detail,
        };
        if changes {
            open.hold_event(event(RunEventKind::Started, None));
        }
        match next.run(req).await {
            Ok(outcome) => {
                open.hold_step(key, stored(&outcome.output, never));
                Ok(outcome)
            }
            Err(failed) => {
                if !failed.error.stops_run() {
                    if changes {
                        let code = Some(failed.error.code.clone());
                        open.hold_event(event(RunEventKind::Failed, code));
                    }
                    let error = stored_error(&failed.error, never);
                    open.hold_step(format!("{key}{FAILED}"), error);
                }
                Err(failed)
            }
        }
    }

    /// A step of a block that committed before: its stored output or error, never a new run.
    async fn replayed(&self, fence: &Fence, key: &str) -> Result<StepOutcome, StepFailure> {
        let Some(journal) = &self.journal else {
            return Err(failure(not_in_block(key)));
        };
        let run_id = fence.run_id.as_str();
        if let Some(output) = journal.get_step(run_id, key).await.map_err(failure)? {
            return Ok(StepOutcome {
                output,
                attempts: 0,
            });
        }
        let failed = journal.get_step(run_id, &format!("{key}{FAILED}")).await;
        match failed.map_err(failure)? {
            Some(error) => Err(failure(
                serde_json::from_value(error).unwrap_or_else(|_| not_in_block(key)),
            )),
            None => Err(failure(not_in_block(key))),
        }
    }
}

/// A journaled step of a node that writes the database.
fn writes_alone(req: &StepCall) -> bool {
    req.options.fence.is_some() && req.options.key.is_some() && writes_db(req)
}

fn writes_db(req: &StepCall) -> bool {
    let contract = req.handler.contract();
    contract.kind == UnitKind::Node && contract.effects.iter().any(|e| e == "db")
}

/// Whether what the step wrote stays although it failed: its contract lists the error in
/// `keepsWrites` (ADR 0027 §6).
fn keeps_writes(contract: &NodeContract, error: &BlokError) -> bool {
    !error.stops_run() && contract.keeps_writes.contains(&error.code)
}

/// `db/write@1` as a run's one commit: its single list commits by itself, in one round trip for
/// a plain statement, so it needs no transaction around it.
async fn write_once(
    once: &OneCommit,
    req: StepCall,
    next: Next<'_>,
) -> Result<StepOutcome, StepFailure> {
    let ran = next.run(req).await;
    match ran {
        Ok(outcome) => {
            once.done();
            let wrote = outcome.output["rowsAffected"].as_u64().unwrap_or(1) > 0;
            if let Some(run) = once.made_up.as_ref().filter(|_| wrote) {
                run.note_change();
            }
            Ok(outcome)
        }
        Err(failed) => Err(StepFailure {
            error: known_outcome(failed.error),
            ..failed
        }),
    }
}

/// A node called on its own, its writes in one transaction as a durable step's are.
async fn call_as_step(
    db: &Arc<dyn SqlGateway>,
    mut req: StepCall,
    next: Next<'_>,
    once: &OneCommit,
) -> Result<StepOutcome, StepFailure> {
    let handler = Arc::clone(&req.handler);
    let tx = db.begin().await.map_err(failure)?;
    let block = TxBlock::open(Arc::clone(&tx));
    req.options.transaction = Some(block.clone());
    let ran = next.run(req).await;
    let keep = match &ran {
        Ok(_) => true,
        Err(failed) => keeps_writes(handler.contract(), &failed.error),
    };
    if keep {
        once.commit(&tx).await.map_err(failure)?;
        block.land();
    } else {
        // A rollback that fails still ends: the connection rolls back when dropped.
        let _ = tx.rollback().await;
    }
    ran
}

impl TxStepLayer {
    /// A durable step that writes the database, outside a block: its `ctx.sql` writes and its
    /// journal row commit in one transaction, so a crash between the two never makes a replay
    /// write again. The transaction begins at the node's first `ctx.sql` and holds a connection
    /// until the step ends.
    async fn lone_step(
        &self,
        journal: &DeferredJournal,
        db: &Arc<dyn SqlGateway>,
        mut req: StepCall,
        next: Next<'_>,
    ) -> Result<StepOutcome, StepFailure> {
        let (Some(fence), Some(key)) = (req.options.fence.take(), step_key(&req.options)) else {
            return next.run(req).await;
        };
        let handler = Arc::clone(&req.handler);
        if let Some(done) = done_before(journal, &fence, &key, &req).await? {
            return Ok(done);
        }
        if let Some(Err(lost)) = without_input(&req) {
            return Err(lost);
        }
        let never = req.options.never_store;
        let event = |kind, detail| RunEvent {
            run_id: fence.run_id.clone(),
            generation: fence.generation,
            step_key: key.clone(),
            kind,
            at_ms: self.clock.now_ms(),
            detail,
        };
        // Earlier effect-free results land with it: the step never commits before its inputs.
        let effects = &handler.contract().effects;
        let only_db = effects.iter().all(|e| e == "db" || e == DB_READ);
        journal
            .start_step(&event(RunEventKind::Started, None), !only_db)
            .await
            .map_err(failure)?;
        let tx = db.begin().await.map_err(failure)?;
        let block = TxBlock::open(Arc::clone(&tx));
        req.options.transaction = Some(block.clone());
        match next.run(req).await {
            Ok(outcome) => {
                let held = BlockJournal {
                    marker: (key.clone(), stored(&outcome.output, never)),
                    ..BlockJournal::default()
                };
                commit_alone(journal, &tx, &fence, &held)
                    .await
                    .map_err(|error| StepFailure {
                        error,
                        attempts: outcome.attempts,
                    })?;
                block.land();
                Ok(outcome)
            }
            Err(failed) if keeps_writes(handler.contract(), &failed.error) => {
                let detail = Some(failed.error.code.clone());
                let event = event(RunEventKind::Failed, detail);
                Err(commit_refusal(journal, (&tx, &block), &fence, (event, never), failed).await)
            }
            Err(failed) => {
                // A rollback that fails still ends: the connection rolls back when dropped.
                let _ = tx.rollback().await;
                if failed.error.stops_run() {
                    return Err(failed);
                }
                let detail = Some(failed.error.code.clone());
                match journal
                    .append_event(&event(RunEventKind::Failed, detail))
                    .await
                {
                    Ok(()) => Err(failed),
                    Err(error) => Err(StepFailure { error, ..failed }),
                }
            }
        }
    }
}

/// What a lone step committed before a crash: its output, or the error its writes were kept with,
/// which a replay answers again instead of writing twice. In an `unwinding` run (CLOUD-35) a step
/// that committed nothing fails with the error that started the unwinding, never a new run.
async fn done_before(
    journal: &DeferredJournal,
    fence: &Fence,
    key: &str,
    req: &StepCall,
) -> Result<Option<StepOutcome>, StepFailure> {
    if let Some(output) = journal.done_step(fence, key).await.map_err(failure)? {
        return Ok(Some(StepOutcome {
            output,
            attempts: 0,
        }));
    }
    if !req.handler.contract().keeps_writes.is_empty() {
        let refused = format!("{key}{FAILED}");
        let stored = journal.done_step(fence, &refused).await.map_err(failure)?;
        if let Some(error) = stored.and_then(|error| serde_json::from_value(error).ok()) {
            return Err(failure(error));
        }
    }
    match &req.options.unwinding {
        Some(stopped) => Err(failure(crate::engine::unwound_error(stopped))),
        None => Ok(None),
    }
}

/// Commits what a refused step wrote, with its `failed` event and its error. When the commit
/// fails the step fails with the store's error, so a refusal is never answered as one that
/// counted when it did not.
async fn commit_refusal(
    journal: &DeferredJournal,
    (tx, block): (&Arc<dyn SqlTransaction>, &TxBlock),
    fence: &Fence,
    (event, never): (RunEvent, bool),
    failed: StepFailure,
) -> StepFailure {
    let error = stored_error(&failed.error, never);
    let held = BlockJournal {
        marker: (format!("{}{FAILED}", event.step_key), error),
        events: vec![event],
        ..BlockJournal::default()
    };
    match commit_alone(journal, tx, fence, &held).await {
        Ok(()) => {
            block.land();
            failed
        }
        Err(error) => StepFailure { error, ..failed },
    }
}

/// Commits a lone step; a commit whose answer was lost counts as done when its row landed.
async fn commit_alone(
    journal: &DeferredJournal,
    tx: &Arc<dyn SqlTransaction>,
    fence: &Fence,
    held: &BlockJournal,
) -> Result<(), BlokError> {
    journal.note_held(&fence.run_id, held);
    let Err(err) = tx.commit(Some((fence, held))).await else {
        return Ok(());
    };
    if err.code != CODE_LEASE_LOST
        && let Ok(Some(_)) = journal.get_step(&fence.run_id, &held.marker.0).await
    {
        return Ok(());
    }
    let _ = tx.rollback().await;
    Err(err)
}

/// A step the committed block never ran: running it now would write outside the block.
fn not_in_block(key: &str) -> BlokError {
    BlokError::unexpected(
        format!(
            "Step \"{key}\" did not run in its committed transaction block, so a replay cannot run it."
        ),
        "engine.transaction",
    )
}

/// After the SQL capability layer: inside a running block, the node's `ctx.sql` joins the
/// block's transaction instead of the database.
pub(crate) struct TxSqlLayer;

#[async_trait]
impl StepLayer for TxSqlLayer {
    fn applies(&self, req: &StepCall) -> bool {
        req.options.transaction.is_some()
    }

    async fn call(&self, mut req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        let open = req.options.transaction.as_ref().and_then(TxBlock::running);
        if let (Some(_), Some(open)) = (&req.sql, open) {
            let read_only = !req.handler.contract().writes_db();
            req.sql = Some(Arc::new(BlockSql {
                tx: Arc::clone(&open.tx),
                read_only,
                made_up: (req.options.one_commit.as_ref()).and_then(|once| once.made_up.clone()),
            }));
        }
        next.run(req).await
    }
}

/// The block's transaction lent to one node; `read_only` for `db.read` nodes.
struct BlockSql {
    tx: Arc<dyn SqlTransaction>,
    read_only: bool,
    /// Told of what changes.
    made_up: Option<MadeUp>,
}

#[async_trait]
impl SqlGateway for BlockSql {
    async fn run(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        let done = self.tx.run(statements, self.read_only).await?;
        if let Some(run) = &self.made_up
            && !self.read_only
            && changes(statements, done.iter().map(|one| one.rows_affected))
        {
            run.note_change();
        }
        Ok(done)
    }

    async fn read(&self, statements: &[SqlStatement]) -> Result<Vec<SqlResult>, BlokError> {
        self.tx.run(statements, true).await
    }

    async fn publish(&self, channel: &str, payload: &Value) -> Result<(), BlokError> {
        if let Some(run) = &self.made_up {
            run.note_change();
        }
        self.tx.publish(channel, payload).await
    }
}
