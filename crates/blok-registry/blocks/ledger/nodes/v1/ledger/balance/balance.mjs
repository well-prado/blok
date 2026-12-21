// ledger/balance@1 (@blok/ledger, ADR 0044 §3): an account's balance in one currency, derived from
// its entries (never a stored column), what its open holds reserve, and what is left available.
// With asOf, the same at that instant: entries written by then, and holds open then (created by
// then, not settled and not expired by then).

function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  return err;
}

function text(value, field, max) {
  if (typeof value !== "string" || !value.trim() || value.length > max) {
    throw fail("invalid_input", `${field} must be a non-blank string of at most ${max} characters.`);
  }
  return value;
}

function instant(asOf, ctx) {
  if (asOf == null) return new Date(ctx?.now ?? Date.now()).toISOString();
  const at = new Date(asOf);
  if (typeof asOf !== "string" || Number.isNaN(at.getTime())) {
    throw fail("invalid_input", "asOf must be an ISO-8601 date-time.");
  }
  return at.toISOString();
}

export default async function execute(input, ctx) {
  const account = text(input?.account, "account", 200);
  const currency = text(input?.currency, "currency", 32);
  const at = instant(input?.asOf, ctx);
  const { rows } = await ctx.sql(
    `SELECT
       (SELECT CAST(COALESCE(SUM(e.amount), 0) AS BIGINT) FROM blok_ledger_entries e
         WHERE e.account = $1 AND e.currency = $2 AND e.created_at <= $3) AS balance,
       (SELECT CAST(COALESCE(SUM(h.amount), 0) AS BIGINT) FROM blok_ledger_holds h
         WHERE h.account = $1 AND h.currency = $2 AND h.created_at <= $3
           AND (h.settled_at IS NULL OR h.settled_at > $3)
           AND (h.expires_at IS NULL OR h.expires_at > $3)) AS held`,
    [account, currency, at],
  );
  const balance = Number(rows[0].balance);
  const held = Number(rows[0].held);
  return { account, currency, balance, held, available: balance - held, asOf: at };
}
