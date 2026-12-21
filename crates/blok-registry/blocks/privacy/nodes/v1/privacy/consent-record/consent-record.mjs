// privacy/consent-record@1 (@blok/privacy, BLOK-85): records one consent decision.
// Insert-only: a revocation is a new row with granted = 0, so the history of every purpose stays
// (LGPD art. 8 §2, GDPR art. 7(1): the controller proves the consent it relies on). `previous` is
// read after the insert, as the row just before it in the purpose's history (BLOK-166), so two
// decisions recorded at once each name the one really before them.
import { randomUUID } from "node:crypto";

const COLUMNS = "id, subject, purpose, terms_version, granted, at";

function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  return err;
}

function clean(input, field) {
  const value = String(input[field]);
  if (value.trim() === "" || value.trim() !== value) {
    throw fail("invalid_input", `${field} must not be blank or have leading or trailing spaces`);
  }
  return value;
}

const decision = (r) => r && { granted: Number(r.granted) === 1, termsVersion: r.terms_version, at: r.at };

function answer(row, prev) {
  const previous = decision(prev) ?? null;
  const granted = Number(row.granted) === 1;
  return {
    id: row.id,
    subject: row.subject,
    purpose: row.purpose,
    termsVersion: row.terms_version,
    granted,
    at: row.at,
    changed: previous === null || previous.granted !== granted || previous.termsVersion !== row.terms_version,
    previous,
  };
}

// The current decision before an insert, and the one before an already recorded row (a replay).
const LATEST = `SELECT ${COLUMNS} FROM blok_privacy_consents
                 WHERE subject = $1 AND purpose = $2 ORDER BY at DESC, id DESC LIMIT 1`;
const BEFORE = `SELECT ${COLUMNS} FROM blok_privacy_consents
                 WHERE subject = $1 AND purpose = $2 AND (at < $3 OR (at = $3 AND id < $4))
                 ORDER BY at DESC, id DESC LIMIT 1`;

// A retry of a step that already recorded its decision answers that decision again.
async function replay(ctx) {
  if (!ctx?.stepKey) return null;
  const { rows } = await ctx.sql(`SELECT ${COLUMNS} FROM blok_privacy_consents WHERE step_key = $1`, [ctx.stepKey]);
  const row = rows[0];
  if (!row) return null;
  const prev = await ctx.sql(BEFORE, [row.subject, row.purpose, row.at, row.id]);
  return answer(row, prev.rows[0]);
}

// After the latest decision, even within its millisecond, so the order of the history is the
// order the decisions were recorded in.
function after(prev) {
  const now = Date.now();
  const last = prev ? Date.parse(prev.at) : Number.NaN;
  return new Date(Number.isNaN(last) ? now : Math.max(now, last + 1)).toISOString();
}

export default async function execute(input, ctx) {
  const done = await replay(ctx);
  if (done) return done;
  const subject = clean(input, "subject");
  const purpose = clean(input, "purpose");
  const termsVersion = clean(input, "termsVersion");
  const { rows } = await ctx.sql(LATEST, [subject, purpose]);
  const row = {
    id: randomUUID(), subject, purpose, terms_version: termsVersion,
    granted: input.granted === true ? 1 : 0, at: after(rows[0]),
  };
  await ctx.sql([{
    sql: `INSERT INTO blok_privacy_consents (id, subject, purpose, terms_version, granted, source, at, step_key)
          VALUES ($1, $2, $3, $4, $5, $6, $7, $8)`,
    params: [row.id, subject, purpose, termsVersion, row.granted, input.source ?? null, row.at, ctx?.stepKey ?? null],
    expect: { rows: 1 },
  }]);
  const prev = await ctx.sql(BEFORE, [subject, purpose, row.at, row.id]);
  return answer(row, prev.rows[0]);
}
