-- @blok/ledger 1.1.0 (ADR 0044 §3, BLOK-164): expired holds are released by a sweep.
-- ledger/expire-holds@1 (cron workflow ledger/expire-holds) marks each open hold whose expires_at
-- has passed as released, with release_reason 'expired' and settled_at = expires_at, the instant it
-- stopped counting; reads already ignored an expired hold, so a balance at any instant is the same
-- before and after the sweep. A release by ledger/release@1 leaves release_reason NULL.
ALTER TABLE blok_ledger_holds ADD COLUMN release_reason TEXT;
CREATE INDEX IF NOT EXISTS blok_ledger_holds_expiry ON blok_ledger_holds (status, expires_at);
