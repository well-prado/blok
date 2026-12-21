// ledger/hold@1 (@blok/ledger, ADR 0044 §3): reserves an amount on an account without moving it.
// An open hold counts against the account's available balance (ledger/balance@1) until
// ledger/release@1 releases or captures it, or it expires. One ctx.sql list (one transaction):
// 1. the hold, by its unique idempotency key (`expect` 1: a key already used stops the list);
// 2. the account takes its turn on its `blok_ledger_accounts` row, as ledger/post@1 does;
// 3. a guard that matches only while available (this hold included) is at least `floor`
//    (`expect` 1), after every earlier posting or hold on the account committed;
// 4. the available balance read back.
import { createHash, randomUUID } from "node:crypto";

const LIMIT = 1_000_000_000_000_000;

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

function integer(value, field, min, max) {
  if (!Number.isSafeInteger(value) || value < min || value > max) {
    throw fail("invalid_input", `${field} must be an integer from ${min} to ${max}.`);
  }
  return value;
}

function readInput(input, ctx) {
  const metadata = input?.metadata ?? null;
  if (metadata !== null && (typeof metadata !== "object" || Array.isArray(metadata))) {
    throw fail("invalid_input", "metadata must be an object.");
  }
  return {
    key: text(input?.idempotencyKey ?? ctx?.stepKey, "idempotencyKey", 255),
    account: text(input?.account, "account", 200),
    currency: text(input?.currency, "currency", 32),
    amount: integer(input?.amount, "amount", 1, LIMIT),
    floor: input?.floor == null ? 0 : integer(input.floor, "floor", -LIMIT, LIMIT),
    ttlSeconds: input?.ttlSeconds == null ? null : integer(input.ttlSeconds, "ttlSeconds", 1, 31_536_000),
    metadata,
  };
}

function answer(row, available, replayed) {
  return {
    holdId: row.id,
    account: row.account,
    currency: row.currency,
    amount: Number(row.amount),
    status: row.status,
    expiresAt: row.expires_at ?? null,
    available,
    replayed,
  };
}

/** A key already used: the first hold when the request is the same, else idempotency_conflict. */
async function replay(ctx, req, hash, now) {
  const [hold] = await ctx.sql("SELECT * FROM blok_ledger_holds WHERE idempotency_key = $1", [req.key]).then((r) => r.rows);
  if (!hold) return null;
  if (hold.request_hash !== hash) {
    throw fail("idempotency_conflict", `The idempotency key ${req.key} already placed another hold.`);
  }
  const { rows } = await ctx.sql(`SELECT ${AVAILABLE} AS available`, [hold.account, hold.currency, now]);
  return answer(hold, Number(rows[0].available), true);
}

export default async function execute(input, ctx) {
  const req = readInput(input, ctx);
  const { key, account, currency, amount, floor, ttlSeconds, metadata } = req;
  const hash = sha256(canonical({ account, currency, amount, floor, ttlSeconds, metadata }));
  const id = `hld_${randomUUID().replace(/-/g, "")}`;
  const now = new Date(ctx?.now ?? Date.now()).toISOString();
  const expiresAt = ttlSeconds === null ? null : new Date(Date.parse(now) + ttlSeconds * 1000).toISOString();
  let results;
  try {
    results = await ctx.sql([
      {
        sql: `INSERT INTO blok_ledger_holds (id, idempotency_key, request_hash, account, currency, amount, status, expires_at, metadata, created_at)
              VALUES ($1, $2, $3, $4, $5, $6, 'open', $7, $8, $9) ON CONFLICT (idempotency_key) DO NOTHING`,
        params: [id, key, hash, account, currency, amount, expiresAt, metadata === null ? null : JSON.stringify(metadata), now],
        expect: { rows: 1 },
      },
      {
        sql: `INSERT INTO blok_ledger_accounts (account, currency, writes) VALUES ($1, $2, 1)
              ON CONFLICT (account, currency) DO UPDATE SET writes = blok_ledger_accounts.writes + 1`,
        params: [account, currency],
      },
      {
        sql: `UPDATE blok_ledger_accounts SET writes = writes WHERE account = $1 AND currency = $2 AND ${AVAILABLE} >= $4`,
        params: [account, currency, now, floor],
        expect: { rows: 1 },
      },
      { sql: `SELECT ${AVAILABLE} AS available`, params: [account, currency, now] },
    ]);
  } catch (err) {
    if (err?.code !== "sql_expect_failed") throw err;
    const first = await replay(ctx, req, hash, now);
    if (first) return first;
    throw fail("insufficient_funds", `${account} (${currency}) has less than ${amount} available above ${floor}.`);
  }
  const row = { id, account, currency, amount, status: "open", expires_at: expiresAt };
  return answer(row, Number(results[3].rows[0].available), false);
}
