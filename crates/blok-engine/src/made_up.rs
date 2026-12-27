//! Runs nobody waits for, started by something that makes up for one a crash cut short (BLOK-557):
//! a cron finds its tick still due, a channel runs again when another replica takes it over. Such
//! a run needs no journal for a single commit either (ADR 0059).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use blok_domain::BlokError;

use crate::ports::{CODE_SQL_EXPECT_FAILED, SqlGateway, SqlStatement, SqlTransaction};

/// Set in `CallOptions::made_up` by whoever starts such a run, who reads it again once it ended.
#[derive(Debug, Clone, Default)]
pub struct MadeUp(Arc<State>);

#[derive(Debug, Default)]
struct State {
    claim: Option<SqlStatement>,
    claimed: AtomicBool,
    changed: AtomicBool,
}

impl MadeUp {
    /// The run's one commit also runs `claim`, whose `expect` fails when somebody else took this
    /// work: then nothing of the run stays, and it ends with `lease_lost`.
    #[must_use]
    pub fn claiming(claim: SqlStatement) -> Self {
        Self(Arc::new(State {
            claim: Some(claim),
            ..State::default()
        }))
    }

    /// Whether the claim is committed. A run that wrote nothing leaves it to its starter.
    pub fn is_claimed(&self) -> bool {
        self.0.claimed.load(Ordering::Acquire)
    }

    pub(crate) fn has_claim(&self) -> bool {
        self.0.claim.is_some()
    }

    /// Whether the run changed a row, or was journaled.
    pub(crate) fn has_changed(&self) -> bool {
        self.0.changed.load(Ordering::Acquire)
    }

    pub(crate) fn note_change(&self) {
        self.0.changed.store(true, Ordering::Release);
    }

    pub(crate) fn note_claimed(&self) {
        if self.has_claim() {
            self.0.claimed.store(true, Ordering::Release);
        }
    }

    /// Runs the claim in `tx`, whose commit makes it count.
    pub(crate) async fn claim_in(&self, tx: &Arc<dyn SqlTransaction>) -> Result<(), BlokError> {
        match &self.0.claim {
            Some(claim) => taken(tx.run(std::slice::from_ref(claim), false).await.map(drop)),
            None => Ok(()),
        }
    }

    /// Commits the claim alone, before a run that goes on as a journaled one.
    pub(crate) async fn claim_on(&self, db: &dyn SqlGateway) -> Result<(), BlokError> {
        self.note_change();
        if let Some(claim) = &self.0.claim {
            taken(db.run(std::slice::from_ref(claim)).await.map(drop))?;
            self.note_claimed();
        }
        Ok(())
    }
}

/// Nobody's row left to claim: another process has the work.
fn taken(claimed: Result<(), BlokError>) -> Result<(), BlokError> {
    claimed.map_err(|err| {
        if err.code == CODE_SQL_EXPECT_FAILED {
            BlokError::lease_lost("one of its trigger", "engine.claim")
        } else {
            err
        }
    })
}

/// Whether one of `statements` may have changed a row. SQLite answers a `SELECT` with the count of
/// the write before it.
pub(crate) fn changes(statements: &[SqlStatement], affected: impl Iterator<Item = u64>) -> bool {
    let reads = |sql: &str| {
        let start = sql.trim_start().get(..6);
        start.is_some_and(|word| word.eq_ignore_ascii_case("select"))
    };
    let mut each = statements.iter().zip(affected);
    each.any(|(statement, rows)| rows > 0 && !reads(&statement.sql))
}
