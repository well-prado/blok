// Official @blok/approvals, asking (adapter: {{ADAPTER}}).
// Keeps the question, its approvers and the trail in one transaction. Only the hash of each link's
// secret is stored: a retried step finds its question by `ctx.stepKey` and makes new links, since
// nobody was told the first ones.
import { CHANNELS, durationMs, event, fail, iso, links, newId } from "../lib/lib.mjs";

function people(list, what) {
  const clean = (list ?? []).map((person) => {
    const kept = { id: person.id.trim(), name: person.name?.trim() || null };
    for (const channel of CHANNELS) kept[channel] = person[channel]?.trim() || null;
    return kept;
  });
  if (clean.some((p) => p.id === "")) fail("invalid_input", `Each of ${what} needs an id.`);
  if (new Set(clean.map((p) => p.id)).size !== clean.length) fail("invalid_input", `${what} lists one id twice.`);
  return clean;
}

function fieldsOf(kind, form) {
  if (kind !== "form") return [];
  const fields = (form ?? []).map((f) => ({
    name: f.name, label: f.label?.trim() || f.name, type: f.type ?? "text", required: f.required ?? false, options: f.options ?? [],
  }));
  if (fields.length === 0) fail("invalid_input", "A form needs at least one field.");
  if (new Set(fields.map((f) => f.name)).size !== fields.length) fail("invalid_input", "The form has two fields with one name.");
  const empty = fields.find((f) => f.type === "select" && f.options.length === 0);
  if (empty) fail("invalid_input", `The field "${empty.name}" is a select with no options.`);
  return fields;
}

function question(input) {
  const title = input.title.trim();
  if (title === "") fail("invalid_input", "title says what is asked.");
  const kind = input.kind ?? "decision";
  const onExpire = input.onExpire ?? "expire";
  const approvers = people(input.approvers, "approvers");
  const escalateTo = people(input.escalateTo, "escalateTo");
  if (kind !== "decision" && ["approve", "refuse"].includes(onExpire)) {
    fail("invalid_input", `onExpire "${onExpire}" is for a decision; a ${kind} can "expire" or "reassign".`);
  }
  if ((onExpire === "reassign") !== (escalateTo.length > 0)) {
    fail("invalid_input", 'escalateTo and onExpire "reassign" go together.');
  }
  const total = durationMs(input.expiresIn, "expiresIn");
  const first = input.remindAfter == null ? total : durationMs(input.remindAfter, "remindAfter");
  if (input.remindAfter != null && first >= total) fail("invalid_input", "remindAfter comes before expiresIn.");
  return { title, kind, onExpire, approvers, escalateTo, total, first, form: fieldsOf(kind, input.form) };
}

export default async function execute(input, ctx) {
  const asked = question(input);
  const { rows } = ctx.stepKey === null
    ? { rows: [] }
    : await ctx.sql("SELECT id, expires_at_ms FROM blok_approvals WHERE step_key = $1", [ctx.stepKey]);
  const id = rows[0]?.id ?? newId();
  const expiresAt = rows[0] ? Number(rows[0].expires_at_ms) : ctx.now + asked.total;
  const { statements, deliveries } = links(id, 1, asked.approvers, input.channels);
  if (!rows[0]) {
    const next = links(id, 2, asked.escalateTo, input.channels);
    statements.unshift({
      sql: `INSERT INTO blok_approvals (id, run_id, step_key, title, details, kind, form_json, requested_by, status, on_expire, expires_in_ms, expires_at_ms, created_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'open', $9, $10, $11, $12)`,
      params: [id, ctx.runId ?? "", ctx.stepKey, asked.title, input.details ?? "", asked.kind, JSON.stringify(asked.form),
        input.requestedBy ?? null, asked.onExpire, asked.total, expiresAt, iso(ctx)],
      expect: { rows: 1 },
    });
    statements.push(...next.statements, event(ctx, id, "asked", { who: input.requestedBy ?? null }));
  }
  await ctx.sql(statements);
  return {
    id,
    event: `approval:${id}`,
    wait: `${asked.first}ms`,
    remind: asked.first < asked.total,
    waitAfterReminder: `${asked.total - asked.first || 1}ms`,
    expiresAt: new Date(expiresAt).toISOString(),
    deliveries,
  };
}
