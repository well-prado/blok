// ledger/expire-holds@1 (@blok/ledger 1.1.0, ADR 0044 §3): releases open holds whose expires_at has
// passed, a batch at a time (cron workflow ledger/expire-holds). Each becomes `released` with
// release_reason 'expired' and settled_at = expires_at: the instant it stopped counting, so
// ledger/balance@1 at any instant answers the same before and after the sweep (reads already ignored
// an expired hold), and no money moves.
//
// One guarded UPDATE: a hold changes only while it is still open and expired, so running it again,
// or two replicas at once, frees each hold once (on Postgres the second one waits on the row and
// then finds it no longer open). Against ledger/release@1 one of the two wins the row: a release
// after the sweep answers the release it already got, a capture fails hold_expired, as it would
// have before the sweep. It takes no turn on blok_ledger_accounts: freeing an expired hold changes
// no available balance.
function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  return err;
}

function readInput(input) {
  const limit = input?.limit ?? 500;
  if (!Number.isSafeInteger(limit) || limit < 1 || limit > 1000) throw fail("invalid_input", "limit must be an integer from 1 to 1000.");
  const account = input?.account ?? null;
  if (account !== null && (typeof account !== "string" || !account.trim())) throw fail("invalid_input", "account must be a non-blank string.");
  return { limit, account };
}

const order = (a, b) => (a.expires_at < b.expires_at ? -1 : a.expires_at > b.expires_at ? 1 : a.id < b.id ? -1 : 1);

export default async function execute(input, ctx) {
  const { limit, account } = readInput(input);
  const now = new Date(ctx?.now ?? Date.now()).toISOString();
  const { rows } = await ctx.sql(
    `UPDATE blok_ledger_holds SET status = 'released', settled_at = expires_at, release_reason = 'expired'
      WHERE id IN (SELECT id FROM blok_ledger_holds
                    WHERE status = 'open' AND expires_at IS NOT NULL AND expires_at <= $1
                      AND ($2 = '' OR account = $2)
                    ORDER BY expires_at, id
                    LIMIT ${limit})
        AND status = 'open' AND expires_at <= $1
      RETURNING id, account, currency, amount, expires_at`,
    [now, account ?? ""],
  );
  const holds = [...rows].sort(order).map((r) => ({
    holdId: r.id, account: r.account, currency: r.currency, amount: Number(r.amount), expiresAt: r.expires_at,
  }));
  return { expired: holds.length, holds, more: holds.length === limit };
}
