// The privacy map of @blok/privacy (ADR 0044, BLOK-85), shared by privacy/export@1 and
// privacy/erase@1 so both read and check it alike.
//
// The map is the app's table blok_privacy_map, filled by the app's own migrations; no route writes
// it. Table and column names come only from it, never from a request: each one must match IDENT
// and is double-quoted (columns qualified by their table), and every value (the subject, a replacement) is a bound parameter.
import { createHash, randomBytes } from "node:crypto";

export const IDENT = /^[a-z_][a-z0-9_]{0,62}$/;
export const ACTIONS = new Set(["delete", "anonymize", "keep"]);
export const PSEUDONYM = "$pseudonym";

// Tables the map may never name: the map and the erasure receipts themselves, and the append-only
// audit trail and ledger, whose rows an erasure must not rewrite (their hashes and balances would
// break). Keep personal data out of them, or reference subjects by an id the app can erase elsewhere.
const PROTECTED = [/^blok_privacy_(map|requests)$/, /^blok_audit_/, /^blok_ledger_/];

export function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  return err;
}

export const subjectHash = (subject) => createHash("sha256").update(String(subject)).digest("hex");

export const pseudonym = () => `erased_${randomBytes(12).toString("hex")}`;

export const quote = (ident) => `"${ident}"`;

// A column always qualified by its table: SQLite reads an unknown "name" alone as a string
// literal (so `WHERE "typo" = $1` would match nothing, silently), but never "table"."name".
export const column = (table, name) => `${quote(table)}.${quote(name)}`;

function parse(row, field) {
  const raw = row[field];
  if (raw === null || raw === undefined || raw === "") return null;
  try {
    return JSON.parse(raw);
  } catch {
    throw invalid(row, `${field} is not JSON`);
  }
}

const invalid = (row, why) =>
  fail("map_invalid", `blok_privacy_map row (${row.table_name}, ${row.subject_column}): ${why}`);

function checkIdent(row, name, what) {
  if (typeof name !== "string" || !IDENT.test(name)) {
    throw invalid(row, `${what} ${JSON.stringify(name)} is not a lowercase SQL identifier`);
  }
}

function anonymizer(row) {
  const set = parse(row, "anonymize_json");
  if (row.action !== "anonymize") return null;
  if (set === null || typeof set !== "object" || Array.isArray(set) || Object.keys(set).length === 0) {
    throw invalid(row, "an anonymize row needs anonymize_json, an object of column to replacement");
  }
  for (const [column, value] of Object.entries(set)) {
    checkIdent(row, column, "anonymize column");
    if (value !== null && !["string", "number", "boolean"].includes(typeof value)) {
      throw invalid(row, `the replacement of ${column} is not null, a string, a number or a boolean`);
    }
  }
  const unlinks = row.subject_column in set && (set[row.subject_column] === null || set[row.subject_column] === PSEUDONYM);
  if (!unlinks) throw invalid(row, `anonymize_json must set ${row.subject_column} to "${PSEUDONYM}" or null`);
  return set;
}

function exportColumns(row) {
  const columns = parse(row, "export_columns_json");
  if (columns === null) return null;
  if (!Array.isArray(columns) || columns.length === 0) throw invalid(row, "export_columns_json is a non-empty list");
  for (const c of columns) checkIdent(row, c, "export column");
  return columns;
}

// One checked map row: { table, column, key, action, set, columns }.
export function entry(row) {
  checkIdent(row, row.table_name, "table");
  checkIdent(row, row.subject_column, "subject_column");
  checkIdent(row, row.subject_key, "subject_key");
  if (PROTECTED.some((p) => p.test(row.table_name))) throw invalid(row, "this table is never erased or exported by the map");
  if (!ACTIONS.has(row.action)) throw invalid(row, `action ${JSON.stringify(row.action)} is not delete, anonymize or keep`);
  return {
    table: row.table_name,
    column: row.subject_column,
    key: row.subject_key,
    action: row.action,
    set: anonymizer(row),
    columns: exportColumns(row),
  };
}

// The whole map, checked, in statement order. Any bad row fails it all (map_invalid): an export
// or an erasure never runs on part of the map.
export async function loadMap(ctx) {
  const { rows } = await ctx.sql(
    `SELECT table_name, subject_column, subject_key, action, anonymize_json, export_columns_json, position
       FROM blok_privacy_map ORDER BY position, table_name, subject_column`,
    [],
  );
  return rows.map(entry);
}

// `identifiers` with the subject's e-mail filled in from @blok/auth's users (BLOK-166) when a map
// row matches by e-mail and the step passed none: the signed-in user's own export and erase
// routes only know ${auth.subject}. An app without @blok/auth keeps the missing_identifier error.
export async function withAuthEmail(ctx, subject, identifiers, map) {
  const given = identifiers ?? {};
  const wanted = map.some((e) => e.key === "email");
  if (!wanted || (typeof given.email === "string" && given.email.trim() !== "")) return identifiers;
  try {
    const { rows } = await ctx.sql("SELECT email FROM blok_auth_users WHERE id = $1", [String(subject)]);
    const email = rows[0]?.email;
    return typeof email === "string" && email !== "" ? { ...given, email } : identifiers;
  } catch {
    return identifiers;
  }
}

// The identifier value a map entry matches: the subject itself, or one of `identifiers`.
export function valueFor(e, subject, identifiers) {
  if (e.key === "subject") return subject;
  const value = identifiers?.[e.key];
  if (typeof value !== "string" || value.trim() === "") {
    throw fail("missing_identifier", `${e.table}.${e.column} holds the subject's ${e.key}; pass identifiers.${e.key}`);
  }
  return value;
}

// Runs statements built from the map; a table or column the database does not have is the map's
// fault (map_invalid), not an outage. `where` names what the map pointed at.
export async function onMap(where, run) {
  try {
    return await run();
  } catch (err) {
    if (err?.code === "sql_expect_failed") throw err;
    const message = String(err?.message ?? err);
    if (/no such (table|column)|does not exist|undefined (table|column)/i.test(message)) {
      throw fail("map_invalid", `blok_privacy_map names ${where}, which the database does not have: ${message}`);
    }
    throw err;
  }
}

export const onTable = (e, run) => onMap(`${e.table}.${e.column}`, run);
