// privacy/export@1 (@blok/privacy, BLOK-85): every row of a subject, from every table the app's
// privacy map names, in one document. Identifiers come from the checked map (lib/privacy/map.mjs),
// values are bound parameters, and it only reads (effects db.read).
import { column, fail, loadMap, onTable, quote, subjectHash, valueFor, withAuthEmail } from "../../../../lib/privacy/map.mjs";

const DEFAULT_ROWS = 1000;

async function rowsOf(ctx, e, value, max) {
  const columns = e.columns ? e.columns.map((c) => `${column(e.table, c)} AS ${quote(c)}`).join(", ") : "*";
  const { rows } = await onTable(e, () =>
    ctx.sql(`SELECT ${columns} FROM ${quote(e.table)} WHERE ${column(e.table, e.column)} = $1 LIMIT $2`, [value, max + 1]),
  );
  const truncated = rows.length > max;
  const kept = truncated ? rows.slice(0, max) : rows;
  return { table: e.table, column: e.column, action: e.action, count: kept.length, truncated, rows: kept };
}

export default async function execute(input, ctx) {
  const subject = String(input.subject);
  if (subject.trim() === "") throw fail("invalid_input", "subject must not be blank");
  const max = input.maxRowsPerTable ?? DEFAULT_ROWS;
  const map = await loadMap(ctx);
  const identifiers = await withAuthEmail(ctx, subject, input.identifiers, map);
  const values = map.map((e) => valueFor(e, subject, identifiers));
  const tables = [];
  for (const [i, e] of map.entries()) tables.push(await rowsOf(ctx, e, values[i], max));
  return {
    subject,
    subjectHash: subjectHash(subject),
    generatedAt: new Date().toISOString(),
    tables,
    total: tables.reduce((n, t) => n + t.count, 0),
  };
}
