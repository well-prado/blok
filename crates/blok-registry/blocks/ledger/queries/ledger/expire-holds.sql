-- @blok/ledger: releases every open hold whose time ran out (workflows/ledger/expire-holds@1).
-- An expired hold already counts for nothing when balances are read; releasing it settles its row
-- the way ledger/release@1 does (settled_at after expires_at tells a sweep from a release). The
-- `status = 'open'` guard lets a release or capture racing with the sweep win cleanly.
UPDATE blok_ledger_holds
   SET status = 'released', settled_at = :now
 WHERE status = 'open'
   AND expires_at IS NOT NULL
   AND expires_at <= :now
RETURNING id, account, currency, amount
