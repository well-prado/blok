// audit/query@1 (@blok/audit, ADR 0042): pages the audit trail newest first, filtered by stream,
// entity, actor, action and period, with an opaque cursor (keyset on (at, id), so a page never skips
// or repeats an event appended meanwhile). Reads only.
const COLUMNS =
  "id, stream, seq, actor, action, entity_type, entity_id, before_json, after_json, meta_json, at, hash";

function fail(code, message) {
  const err = new Error(message);
  err.code = code;
  return err;
}

function instant(value, name) {
  const t = new Date(value);
  if (Number.isNaN(t.getTime())) throw fail("invalid_input", `${name} is not a date-time`);
  return t.toISOString();
}

function decodeCursor(cursor) {
  try {
    const [at, id] = JSON.parse(Buffer.from(cursor, "base64url").toString("utf8"));
    if (typeof at === "string" && typeof id === "string") return [at, id];
  } catch {
    // fall through
  }
  throw fail("invalid_input", "cursor is not one this node gave");
}

const encodeCursor = (r) => Buffer.from(JSON.stringify([r.at, r.id])).toString("base64url");

function filters(input) {
  const where = [];
  const params = [];
  const p = (value) => {
    params.push(value);
    return `$${params.length}`;
  };
  for (const [field, column] of [["stream", "stream"], ["entityType", "entity_type"], ["entityId", "entity_id"], ["actor", "actor"], ["action", "action"]])
    if (input[field] != null) where.push(`${column} = ${p(input[field])}`);
  if (input.since != null) where.push(`at >= ${p(instant(input.since, "since"))}`);
  if (input.until != null) where.push(`at < ${p(instant(input.until, "until"))}`);
  if (input.cursor != null) {
    const [at, id] = decodeCursor(input.cursor);
    const a = p(at);
    where.push(`(at < ${a} OR (at = ${a} AND id < ${p(id)}))`);
  }
  return { where: where.length ? `WHERE ${where.join(" AND ")}` : "", params };
}

const parse = (text) => (text === null || text === undefined ? null : JSON.parse(text));

const item = (r) => ({
  id: r.id, stream: r.stream, seq: Number(r.seq), actor: r.actor, action: r.action,
  entityType: r.entity_type ?? null, entityId: r.entity_id ?? null,
  before: parse(r.before_json), after: parse(r.after_json), meta: parse(r.meta_json),
  at: r.at, hash: r.hash,
});

export default async function execute(input, ctx) {
  const limit = input.limit ?? 50;
  const { where, params } = filters(input);
  const { rows } = await ctx.sql(
    `SELECT ${COLUMNS} FROM blok_audit_events ${where} ORDER BY at DESC, id DESC LIMIT ${limit + 1}`,
    params,
  );
  const page = rows.slice(0, limit);
  const more = rows.length > limit;
  return { items: page.map(item), hasMore: more, nextCursor: more ? encodeCursor(page[page.length - 1]) : null };
}
