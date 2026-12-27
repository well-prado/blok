// Official @blok/approvals, answering (adapter: {{ADAPTER}}).
// Finds who answers, checks the answer against the question, and settles it with one UPDATE that
// only an open question takes: of two answers at once, one wins and the other is told who did.
import { approval, event, fail, known, sha256 } from "../lib/lib.mjs";

const BUTTONS = ["slack", "telegram", "whatsapp"];
const DONE = ["approved", "refused", "answered"];

/** The approver's row, whatever round they were asked in. */
async function person(input, row, ctx) {
  const ways = [input.token, input.address, input.subject].filter((way) => way != null && way !== "");
  if (ways.length !== 1) fail("invalid_input", "Give one of token, address and subject.");
  const { rows } = await ctx.sql(
    "SELECT * FROM blok_approval_approvers WHERE approval_id = $1 ORDER BY round DESC", [row.id]);
  const find = (is) => {
    const found = rows.filter(is);
    return found.find((r) => Number(r.round) === Number(row.round)) ?? found[0] ?? null;
  };
  if (input.token) return find((r) => r.token_hash === sha256(input.token)) ?? fail("invalid_link", "This link is not valid.");
  if (input.address && !BUTTONS.includes(input.via)) fail("invalid_input", "address goes with via: slack, telegram or whatsapp.");
  const pressed = known(input.via, input.address);
  const at = (address) => find((r) => known(input.via, r[input.via]) === address);
  // Asked in a channel or a group: whoever is there answers for it. A person's own chat on Telegram
  // has the person's id, and a group's is negative.
  const place = input.via === "telegram" && !input.place?.startsWith("-") ? null : input.place;
  const found = input.address ? at(pressed) ?? (place ? at(place) : null) : find((r) => r.approver_id === input.subject);
  if (found && Number(found.round) <= Number(row.round)) return found;
  const who = input.subject ?? input.address;
  await ctx.sql([event(ctx, row.id, "denied", { who, via: input.via ?? "app" })]);
  return fail("not_approver", "You are not one of the people who may answer this.");
}

const refuse = (field, message) => fail("invalid_input", message, { field });

function fieldValue(field, raw) {
  if (field.type === "checkbox") {
    const on = raw === true || raw === "on" || raw === "true";
    return on || !field.required ? on : refuse(field.name, `${field.label} must be checked.`);
  }
  const text = raw == null ? "" : String(raw).trim();
  if (text === "") return field.required ? refuse(field.name, `${field.label} is required.`) : null;
  if (text.length > 20_000) refuse(field.name, `${field.label} is too long.`);
  if (field.type === "number") {
    const number = Number(text);
    return Number.isFinite(number) ? number : refuse(field.name, `${field.label} must be a number.`);
  }
  if (field.type === "email" && !/^[^@\s]+@[^@\s]+\.[^@\s]+$/.test(text)) refuse(field.name, `${field.label} must be an e-mail address.`);
  if (field.type === "date" && !/^\d{4}-\d{2}-\d{2}$/.test(text)) refuse(field.name, `${field.label} must be a date.`);
  if (field.type === "select" && !field.options.includes(text)) refuse(field.name, `${field.label} must be one of the options.`);
  return text;
}

/** What this answer settles the question as. */
function answerTo(row, input) {
  if (row.kind === "decision") {
    if (!input.decision) fail("invalid_input", "Approve or refuse.");
    return { status: input.decision === "approve" ? "approved" : "refused", answer: null };
  }
  if (row.kind === "text") {
    const text = input.text?.trim() ?? "";
    return text === "" ? refuse("text", "Write an answer.") : { status: "answered", answer: text };
  }
  const given = input.fields ?? {};
  const pairs = JSON.parse(row.form_json).map((f) => [f.name, fieldValue(f, given[`f_${f.name}`] ?? given[f.name])]);
  return { status: "answered", answer: Object.fromEntries(pairs) };
}

/** A question already settled: the same answer from the same person is the same click. */
function settled(row, who, given) {
  if (!DONE.includes(row.status) || row.decided_by === null) fail("approval_closed", "This question is closed.");
  const same = given !== null && row.decided_by === who.approver_id && row.status === given.status
    && (row.answer_json ?? null) === (given.answer === null ? null : JSON.stringify(given.answer));
  if (!same) {
    const name = row.decided_name ?? row.decided_by;
    fail("already_answered", `${name} answered first.`, { outcome: row.status, by: name });
  }
  return true;
}

export default async function execute(input, ctx) {
  let row = await approval(ctx, input.id);
  if (!row) fail("invalid_link", "This link is not valid.");
  const who = await person(input, row, ctx);
  const via = input.via ?? (input.token ? "link" : "app");
  let given;
  if (row.status === "open") {
    if (Number(who.round) !== Number(row.round)) fail("approval_closed", "This question was handed to other people.");
    if (ctx.now >= Number(row.expires_at_ms)) fail("approval_closed", "The time to answer is over.");
    given = answerTo(row, input);
  } else {
    if (!DONE.includes(row.status)) fail("approval_closed", "This question is closed.");
    // An answer that would not fit is only another answer now.
    try { given = answerTo(row, input); } catch { given = null; }
  }
  let replayed = row.status !== "open" && settled(row, who, given);
  if (!replayed) {
    try {
      await ctx.sql([
        { sql: `UPDATE blok_approvals SET status = $2, decided_at = $3, decided_by = $4, decided_name = $5, decided_via = $6, comment = $7, answer_json = $8
                WHERE id = $1 AND status = 'open' AND round = $9`,
          params: [row.id, given.status, new Date(ctx.now).toISOString(), who.approver_id, who.name, via,
            input.comment?.trim() || null, given.answer === null ? null : JSON.stringify(given.answer), who.round],
          expect: { rows: 1 } },
        event(ctx, row.id, given.status, { who: who.approver_id, via, detail: input.comment?.trim() || (input.place && input.place !== input.address && who[via] === input.place ? `pressed by ${input.address}` : null) }),
      ]);
    } catch (err) {
      if (err.code !== "sql_expect_failed") throw err;
      row = await approval(ctx, row.id);
      if (row.status === "open") fail("approval_closed", "This question was handed to other people.");
      replayed = settled(row, who, given);
    }
  }
  return {
    id: row.id, run: row.run_id, event: `approval:${row.id}`, outcome: given.status, replayed,
    title: row.title, by: { id: who.approver_id, name: who.name ?? who.approver_id },
  };
}
