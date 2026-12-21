// ledger/entries@1 (@blok/ledger, ADR 0044 §3): an account's statement, newest first, one page at
// a time. The order (created_at, transaction_id, line) is total, so a cursor resumes exactly after
// the last line it returned, whatever was posted since.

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

const encode = (row) => Buffer.from(JSON.stringify([row.created_at, row.transaction_id, Number(row.line)])).toString("base64url");

function decode(cursor) {
  try {
    const at = JSON.parse(Buffer.from(cursor, "base64url").toString("utf8"));
    if (Array.isArray(at) && at.length === 3 && typeof at[0] === "string" && typeof at[1] === "string" && Number.isSafeInteger(at[2])) {
      return at;
    }
  } catch {
    // falls through to the refusal below
  }
  throw fail("invalid_input", "cursor is not one this node returned.");
}

function metadataOf(raw) {
  if (raw == null) return null;
  try {
    const value = JSON.parse(raw);
    return value && typeof value === "object" && !Array.isArray(value) ? value : null;
  } catch {
    return null;
  }
}

export default async function execute(input, ctx) {
  const account = text(input?.account, "account", 200);
  const currency = input?.currency == null ? null : text(input.currency, "currency", 32);
  const limit = input?.limit ?? 50;
  if (!Number.isSafeInteger(limit) || limit < 1 || limit > 200) {
    throw fail("invalid_input", "limit must be an integer from 1 to 200.");
  }
  const params = [account, currency, limit + 1];
  let after = "";
  if (input?.cursor != null) {
    params.push(...decode(input.cursor));
    after = `AND (e.created_at < $4 OR (e.created_at = $4 AND (e.transaction_id < $5
                OR (e.transaction_id = $5 AND e.line < $6))))`;
  }
  const { rows } = await ctx.sql(
    `SELECT e.transaction_id, e.line, e.account, e.currency, e.amount, e.created_at, t.metadata
       FROM blok_ledger_entries e JOIN blok_ledger_transactions t ON t.id = e.transaction_id
      WHERE e.account = $1 AND ($2 IS NULL OR e.currency = $2) ${after}
      ORDER BY e.created_at DESC, e.transaction_id DESC, e.line DESC
      LIMIT $3`,
    params,
  );
  const page = rows.slice(0, limit);
  return {
    entries: page.map((r) => ({
      transactionId: r.transaction_id,
      line: Number(r.line),
      account: r.account,
      currency: r.currency,
      amount: Number(r.amount),
      createdAt: r.created_at,
      metadata: metadataOf(r.metadata),
    })),
    nextCursor: rows.length > limit ? encode(page[page.length - 1]) : null,
  };
}
