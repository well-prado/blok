// ledger/post@1 (@blok/ledger, ADR 0044 §3): posts one balanced transaction as one ctx.sql list, so
// it is written whole or not at all.
//
// 1. The transaction row, by its unique idempotency key (`expect` 1: a key already posted stops the
//    list, and the key's first body decides between a replay and `idempotency_conflict`).
// 2. Every account it touches, in one order (so two postings never deadlock), takes its turn on its
//    `blok_ledger_accounts` row: a later posting on the same account waits for this one to end.
// 3. The entries.
// 4. For each account whose entries set a `floor` and that this posting takes from, a guard that
//    matches only while its available balance (entries minus open holds) is at least the floor
//    (`expect` 1). It runs after the account's turn began, so it sees every posting committed
//    before: two concurrent postings cannot both overdraw.
// 5. What the database now holds: the sum per currency of this posting, the floored accounts.
import { createHash, randomUUID } from "node:crypto";

const LIMIT = 1_000_000_000_000_000; // 10^15 minor units per line

function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  return err;
}

/** JSON with sorted keys, so the same request always hashes the same. */
function canonical(value) {
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
  if (value && typeof value === "object") {
    const keys = Object.keys(value).sort();
    return `{${keys.map((k) => `${JSON.stringify(k)}:${canonical(value[k])}`).join(",")}}`;
  }
  return JSON.stringify(value ?? null);
}

const sha256 = (text) => createHash("sha256").update(text).digest("hex");

/** The account's available balance at `$3`: its entries minus its open, unexpired holds. */
const AVAILABLE = `(SELECT CAST(COALESCE(SUM(e.amount), 0) AS BIGINT) FROM blok_ledger_entries e
      WHERE e.account = $1 AND e.currency = $2)
  - (SELECT CAST(COALESCE(SUM(h.amount), 0) AS BIGINT) FROM blok_ledger_holds h
      WHERE h.account = $1 AND h.currency = $2 AND h.status = 'open'
        AND (h.expires_at IS NULL OR h.expires_at > $3))`;

function text(value, field, max) {
  if (typeof value !== "string" || !value.trim() || value.length > max) {
    throw fail("invalid_input", `${field} must be a non-blank string of at most ${max} characters.`);
  }
  return value;
}

function integer(value, field, { allowZero }) {
  if (!Number.isSafeInteger(value) || Math.abs(value) > LIMIT || (!allowZero && value === 0)) {
    throw fail("invalid_input", `${field} must be a${allowZero ? "n" : " non-zero"} integer (minor units) within ±10^15.`);
  }
  return value;
}

function readEntries(raw) {
  if (!Array.isArray(raw) || raw.length < 2 || raw.length > 500) {
    throw fail("invalid_input", "entries must list 2 to 500 lines.");
  }
  return raw.map((e, i) => ({
    account: text(e?.account, `entries[${i}].account`, 200),
    currency: text(e?.currency, `entries[${i}].currency`, 32),
    amount: integer(e?.amount, `entries[${i}].amount`, { allowZero: false }),
    floor: e?.floor == null ? null : integer(e.floor, `entries[${i}].floor`, { allowZero: true }),
  }));
}

/** Per account and currency: the net movement and the highest floor its lines set. */
function accountsOf(entries) {
  const byKey = new Map();
  const totals = new Map();
  for (const e of entries) {
    const key = JSON.stringify([e.account, e.currency]);
    const acc = byKey.get(key) ?? { account: e.account, currency: e.currency, net: 0n, floor: null };
    acc.net += BigInt(e.amount);
    if (e.floor !== null) acc.floor = acc.floor === null ? e.floor : Math.max(acc.floor, e.floor);
    byKey.set(key, acc);
    totals.set(e.currency, (totals.get(e.currency) ?? 0n) + BigInt(e.amount));
  }
  for (const [currency, total] of totals) {
    if (total !== 0n) throw fail("unbalanced", `The ${currency} lines add up to ${total}, not 0.`);
  }
  return [...byKey.entries()].sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)).map(([, acc]) => acc);
}

const TOTALS = `SELECT currency, CAST(SUM(amount) AS BIGINT) AS total FROM blok_ledger_entries
  WHERE transaction_id = $1 GROUP BY currency ORDER BY currency`;

/** The list, and the accounts it guards: its last statements read their available balance. */
function statements({ id, key, hash, metadata, now, entries, accounts }) {
  const guarded = accounts.filter((a) => a.floor !== null && a.net < 0n);
  const list = [
    {
      sql: `INSERT INTO blok_ledger_transactions (id, idempotency_key, request_hash, metadata, created_at)
            VALUES ($1, $2, $3, $4, $5) ON CONFLICT (idempotency_key) DO NOTHING`,
      params: [id, key, hash, metadata, now],
      expect: { rows: 1 },
    },
    ...accounts.map((a) => ({
      sql: `INSERT INTO blok_ledger_accounts (account, currency, writes) VALUES ($1, $2, 1)
            ON CONFLICT (account, currency) DO UPDATE SET writes = blok_ledger_accounts.writes + 1`,
      params: [a.account, a.currency],
    })),
    ...entries.map((e, line) => ({
      sql: `INSERT INTO blok_ledger_entries (transaction_id, line, account, currency, amount, created_at)
            VALUES ($1, $2, $3, $4, $5, $6)`,
      params: [id, line, e.account, e.currency, e.amount, now],
    })),
    ...guarded.map((a) => ({
      sql: `UPDATE blok_ledger_accounts SET writes = writes
            WHERE account = $1 AND currency = $2 AND ${AVAILABLE} >= $4`,
      params: [a.account, a.currency, now, a.floor],
      expect: { rows: 1 },
    })),
    { sql: TOTALS, params: [id] },
    ...guarded.map((a) => ({ sql: `SELECT ${AVAILABLE} AS available`, params: [a.account, a.currency, now] })),
  ];
  return { list, guarded };
}

/** The answer for a key already posted: the first posting, read back, when the body is the same. */
async function replay(ctx, key, hash) {
  const [tx] = await ctx.sql(
    "SELECT id, request_hash, created_at FROM blok_ledger_transactions WHERE idempotency_key = $1",
    [key],
  ).then((r) => r.rows);
  if (!tx) return null;
  if (tx.request_hash !== hash) {
    throw fail("idempotency_conflict", `The idempotency key ${key} already posted another transaction.`);
  }
  const [lines, totals] = await ctx.sql([
    {
      sql: "SELECT account, currency, amount FROM blok_ledger_entries WHERE transaction_id = $1 ORDER BY line",
      params: [tx.id],
    },
    { sql: TOTALS, params: [tx.id] },
  ]);
  return {
    transactionId: tx.id,
    idempotencyKey: key,
    createdAt: tx.created_at,
    replayed: true,
    entries: lines.rows.map((r) => ({ account: r.account, currency: r.currency, amount: Number(r.amount) })),
    totals: totals.rows.map((r) => ({ currency: r.currency, total: Number(r.total) })),
    floors: [],
  };
}

export default async function execute(input, ctx) {
  const entries = readEntries(input?.entries);
  const accounts = accountsOf(entries);
  const key = text(input?.idempotencyKey ?? ctx?.stepKey, "idempotencyKey", 255);
  const metadata = input?.metadata ?? null;
  if (metadata !== null && (typeof metadata !== "object" || Array.isArray(metadata))) {
    throw fail("invalid_input", "metadata must be an object.");
  }
  const hash = sha256(canonical({ entries, metadata }));
  const id = `ltx_${randomUUID().replace(/-/g, "")}`;
  const now = new Date(ctx?.now ?? Date.now()).toISOString();
  const json = metadata === null ? null : JSON.stringify(metadata);
  const { list, guarded } = statements({ id, key, hash, metadata: json, now, entries, accounts });
  let results;
  try {
    results = await ctx.sql(list);
  } catch (err) {
    if (err?.code !== "sql_expect_failed") throw err;
    const first = await replay(ctx, key, hash);
    if (first) return first;
    const names = guarded.map((a) => `${a.account} (${a.currency})`).join(", ");
    throw fail("insufficient_funds", `The posting would take ${names} below its floor.`);
  }
  const floorRows = results.slice(results.length - guarded.length);
  const totalsRows = results[results.length - guarded.length - 1].rows;
  return {
    transactionId: id,
    idempotencyKey: key,
    createdAt: now,
    replayed: false,
    entries: entries.map(({ account, currency, amount }) => ({ account, currency, amount })),
    totals: totalsRows.map((r) => ({ currency: r.currency, total: Number(r.total) })),
    floors: guarded.map((a, i) => ({
      account: a.account,
      currency: a.currency,
      floor: a.floor,
      available: Number(floorRows[i].rows[0].available),
    })),
  };
}
