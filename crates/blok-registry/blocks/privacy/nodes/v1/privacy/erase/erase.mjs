// privacy/erase@1 (@blok/privacy, BLOK-85): erases a subject as the app's privacy map says (LGPD
// art. 18 VI, GDPR art. 17): deletes, anonymizes or keeps (a legal hold) every mapped row of the
// subject, and writes a receipt (blok_privacy_requests) in the same transaction.
//
// Safety: table and column names come only from the checked map (lib/privacy/map.mjs: a strict
// identifier pattern, then quoted); the subject and every replacement are bound parameters.
// One transaction: it counts the subject's rows first, then runs every statement in one ctx.sql
// list, each guarded by `expect` with the count it read, so the receipt says exactly what changed;
// a row added or removed in between rolls it all back and it counts again (then erase_conflict,
// retryable). Idempotent: once erased, the map matches no row of the subject (deleted, or unlinked
// by anonymize), so erasing again changes nothing; the same step (ctx.stepKey) answers its receipt.
import { randomUUID } from "node:crypto";
import { PSEUDONYM, column, fail, loadMap, onMap, onTable, pseudonym, quote, subjectHash, valueFor, withAuthEmail } from "../../../../lib/privacy/map.mjs";

const TRIES = 4;

async function counts(ctx, map, values) {
  const out = [];
  for (const [i, e] of map.entries()) {
    const { rows } = await onTable(e, () =>
      ctx.sql(`SELECT COUNT(*) AS n FROM ${quote(e.table)} WHERE ${column(e.table, e.column)} = $1`, [values[i]]),
    );
    out.push(Number(rows[0]?.n ?? 0));
  }
  return out;
}

function statement(e, value, rows, alias) {
  if (e.action === "delete") {
    return { sql: `DELETE FROM ${quote(e.table)} WHERE ${column(e.table, e.column)} = $1`, params: [value], expect: { rows } };
  }
  const columns = Object.keys(e.set);
  const assignments = columns.map((c, i) => `${quote(c)} = $${i + 1}`).join(", ");
  const params = columns.map((c) => (e.set[c] === PSEUDONYM ? alias : e.set[c]));
  return {
    sql: `UPDATE ${quote(e.table)} SET ${assignments} WHERE ${column(e.table, e.column)} = $${columns.length + 1}`,
    params: [...params, value],
    expect: { rows },
  };
}

function receipt(input, map, found) {
  const tables = map.map((e, i) => ({ table: e.table, column: e.column, action: e.action, rows: found[i] }));
  const total = (action) => tables.filter((t) => t.action === action).reduce((n, t) => n + t.rows, 0);
  return {
    requestId: randomUUID(),
    subjectHash: subjectHash(input.subject),
    at: new Date().toISOString(),
    tables,
    deleted: total("delete"),
    anonymized: total("anonymize"),
    retained: total("keep"),
  };
}

// One try: counts, then the receipt and every statement in one transaction. null when a count
// moved between the two (the transaction rolled back).
async function attempt(input, ctx, map, values) {
  const found = await counts(ctx, map, values);
  const out = receipt(input, map, found);
  const alias = pseudonym();
  const list = [{
    sql: `INSERT INTO blok_privacy_requests (id, kind, subject_hash, requested_by, reason, summary_json, at, step_key)
          VALUES ($1, 'erase', $2, $3, $4, $5, $6, $7)`,
    params: [out.requestId, out.subjectHash, input.requestedBy ?? null, input.reason ?? null, JSON.stringify(out), out.at, ctx?.stepKey ?? null],
    expect: { rows: 1 },
  }];
  map.forEach((e, i) => {
    if (e.action !== "keep") list.push(statement(e, values[i], found[i], alias));
  });
  try {
    await onMap("a table or column", () => ctx.sql(list));
  } catch (err) {
    if (err?.code === "sql_expect_failed") return null;
    throw err;
  }
  return out;
}

async function replay(ctx) {
  if (!ctx?.stepKey) return null;
  const { rows } = await ctx.sql("SELECT summary_json FROM blok_privacy_requests WHERE step_key = $1", [ctx.stepKey]);
  return rows[0] ? JSON.parse(rows[0].summary_json) : null;
}

export default async function execute(input, ctx) {
  if (String(input.subject).trim() === "") throw fail("invalid_input", "subject must not be blank");
  const done = await replay(ctx);
  if (done) return done;
  const map = await loadMap(ctx);
  const identifiers = await withAuthEmail(ctx, input.subject, input.identifiers, map);
  const values = map.map((e) => valueFor(e, input.subject, identifiers));
  for (let n = 1; n <= TRIES; n++) {
    const out = await attempt(input, ctx, map, values);
    if (out) return out;
  }
  throw fail("erase_conflict", "the subject's rows kept changing while they were being erased; nothing was changed");
}
