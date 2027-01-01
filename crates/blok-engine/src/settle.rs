//! A step acts outside only once all its run read before is stored (BLOK-751, ADR 0022).
//!
//! `DeferredJournal::start_step` stores what was read before the step began. Asking the budgets,
//! the secrets and the store takes a while after that, and a branch beside this one may finish a
//! read meanwhile. This layer is the last before the handler, on every try, and stores those too.

use std::sync::Arc;

use async_trait::async_trait;
use blok_domain::UnitKind;

use crate::deferred::DeferredJournal;
use crate::layers::{Next, StepCall, StepFailure, StepLayer, StepOutcome};

pub(crate) struct SettleLayer(pub(crate) Arc<DeferredJournal>);

#[async_trait]
impl StepLayer for SettleLayer {
    /// Not in a transaction: it may hold the database's only writer, and what it wrote shows only
    /// when it commits.
    fn applies(&self, req: &StepCall) -> bool {
        req.options.transaction.is_none()
            && req.contract.kind == UnitKind::Node
            && req.contract.leaves_a_change()
            && (req.options.fence.as_ref()).is_some_and(|fence| self.0.defers(&fence.run_id))
    }

    async fn call(&self, req: StepCall, next: Next<'_>) -> Result<StepOutcome, StepFailure> {
        if let Some(fence) = &req.options.fence {
            let stored = self.0.settle(fence).await;
            stored.map_err(|error| StepFailure { error, attempts: 0 })?;
        }
        next.run(req).await
    }
}
