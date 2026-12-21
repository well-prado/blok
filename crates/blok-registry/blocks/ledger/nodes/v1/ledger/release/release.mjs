// ledger/release@1 (@blok/ledger, ADR 0044 §3): settles an open hold, once.
// - release: the hold stops counting against the account; no money moves.
// - capture: the held amount (or part of it, the rest freed) moves to `destination` as a posting
//   (key `blok_ledger:hold:<holdId>`), in the same transaction that marks the hold captured.
//   The hold already reserved the money, so no floor is checked; an expired hold cannot be captured.
// The hold's row changes only `WHERE status = 'open'` (`expect` 1): two settlements racing for one
// hold cannot both win. Asking again for the settlement a hold already got answers it (replayed:
// true); asking for another one is hold_settled. A hold ledger/expire-holds@1 released (expired)
// releases again as a replay and refuses a capture with hold_expired.
import { createHash, randomUUID } from "node:crypto";

function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  return err;
}

function canonical(value) {
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
  if (value && typeof value === "object") {
    const keys = Object.keys(value).sort();
    return `{${keys.map((k) => `${JSON.stringify(k)}:${canonical(value[k])}`).join(",")}}`;
  }
  return JSON.stringify(value ?? null);
}

const sha256 = (text) => createHash("sha256").update(text).digest("hex");

function text(value, field, max) {
  if (typeof value !== "string" || !value.trim() || value.length > max) {
    throw fail("invalid_input", `${field} must be a non-blank string of at most ${max} characters.`);
  }
  return value;
}

function readInput(input) {
  const action = input?.action;
  if (action !== "release" && action !== "capture") {
    throw fail("invalid_input", "action must be release or capture.");
  }
  const metadata = input?.metadata ?? null;
  if (metadata !== null && (typeof metadata !== "object" || Array.isArray(metadata))) {
    throw fail("invalid_input", "metadata must be an object.");
  }
  const capture = action === "capture";
  if (!capture && (input?.destination != null || input?.amount != null)) {
    throw fail("invalid_input", "destination and amount only go with capture.");
  }
  return {
    holdId: text(input?.holdId, "holdId", 64),
    action,
    destination: capture ? text(input?.destination, "destination", 200) : null,
    amount: input?.amount ?? null,
    metadata,
  };
}

const loadHold = (ctx, id) =>
  ctx.sql("SELECT * FROM blok_ledger_holds WHERE id = $1", [id]).then((r) => r.rows[0] ?? null);

function answer(hold, replayed) {
  return {
    holdId: hold.id,
    status: hold.status,
    account: hold.account,
    currency: hold.currency,
    amount: Number(hold.amount),
    capturedAmount: hold.captured_amount == null ? null : Number(hold.captured_amount),
    destination: hold.capture_account ?? null,
    transactionId: hold.transaction_id ?? null,
    replayed,
  };
}

/**
 * A hold no longer open: the same settlement again is a replay, anything else hold_settled; a
 * capture of a hold ledger/expire-holds@1 released is hold_expired, as before the sweep.
 */
function settled(hold, req) {
  if (req.action === "capture" && hold.status === "released" && hold.release_reason === "expired") {
    throw fail("hold_expired", `Hold ${hold.id} expired at ${hold.expires_at}.`);
  }
  const same =
    hold.status === (req.action === "capture" ? "captured" : "released") &&
    (req.action === "release" ||
      (hold.capture_account === req.destination && Number(hold.captured_amount) === (req.amount ?? Number(hold.amount))));
  if (same) return answer(hold, true);
  throw fail("hold_settled", `Hold ${hold.id} was already ${hold.status}.`);
}

async function release(ctx, hold, now) {
  await ctx.sql([
    {
      sql: "UPDATE blok_ledger_holds SET status = 'released', settled_at = $2 WHERE id = $1 AND status = 'open'",
      params: [hold.id, now],
      expect: { rows: 1 },
    },
  ]);
}

async function capture(ctx, hold, req, now) {
  const amount = req.amount;
  const txId = `ltx_${randomUUID().replace(/-/g, "")}`;
  const key = `blok_ledger:hold:${hold.id}`;
  const hash = sha256(canonical({ holdId: hold.id, destination: req.destination, amount, metadata: req.metadata }));
  const turns = [hold.account, req.destination].sort().map((account) => ({
    sql: `INSERT INTO blok_ledger_accounts (account, currency, writes) VALUES ($1, $2, 1)
          ON CONFLICT (account, currency) DO UPDATE SET writes = blok_ledger_accounts.writes + 1`,
    params: [account, hold.currency],
  }));
  const line = (n, account, value) => ({
    sql: `INSERT INTO blok_ledger_entries (transaction_id, line, account, currency, amount, created_at)
          VALUES ($1, $2, $3, $4, $5, $6)`,
    params: [txId, n, account, hold.currency, value, now],
  });
  await ctx.sql([
    ...turns,
    {
      sql: `INSERT INTO blok_ledger_transactions (id, idempotency_key, request_hash, metadata, created_at)
            VALUES ($1, $2, $3, $4, $5) ON CONFLICT (idempotency_key) DO NOTHING`,
      params: [txId, key, hash, req.metadata === null ? null : JSON.stringify(req.metadata), now],
      expect: { rows: 1 },
    },
    {
      sql: `UPDATE blok_ledger_holds SET status = 'captured', settled_at = $2, captured_amount = $3,
              capture_account = $4, transaction_id = $5
            WHERE id = $1 AND status = 'open' AND (expires_at IS NULL OR expires_at > $2)`,
      params: [hold.id, now, amount, req.destination, txId],
      expect: { rows: 1 },
    },
    line(0, hold.account, -amount),
    line(1, req.destination, amount),
  ]);
}

const expired = (hold, now) => hold.expires_at != null && hold.expires_at <= now;

export default async function execute(input, ctx) {
  const req = readInput(input);
  const hold = await loadHold(ctx, req.holdId);
  if (!hold) throw fail("hold_not_found", `No hold ${req.holdId}.`);
  if (hold.status !== "open") return settled(hold, req);
  const now = new Date(ctx?.now ?? Date.now()).toISOString();
  if (req.action === "capture") {
    req.amount ??= Number(hold.amount);
    if (!Number.isSafeInteger(req.amount) || req.amount < 1 || req.amount > Number(hold.amount)) {
      throw fail("invalid_input", `amount must be an integer from 1 to the held ${hold.amount}.`);
    }
    if (req.destination === hold.account) throw fail("invalid_input", "destination must be another account.");
    if (expired(hold, now)) throw fail("hold_expired", `Hold ${hold.id} expired at ${hold.expires_at}.`);
  }
  try {
    if (req.action === "capture") await capture(ctx, hold, req, now);
    else await release(ctx, hold, now);
  } catch (err) {
    if (err?.code !== "sql_expect_failed") throw err;
    const current = await loadHold(ctx, req.holdId);
    if (current.status !== "open") return settled(current, req);
    if (expired(current, new Date(ctx?.now ?? Date.now()).toISOString())) throw fail("hold_expired", `Hold ${hold.id} expired.`);
    throw fail("idempotency_conflict", `Another transaction already uses the key of hold ${hold.id}.`);
  }
  return answer(await loadHold(ctx, req.holdId), false);
}
