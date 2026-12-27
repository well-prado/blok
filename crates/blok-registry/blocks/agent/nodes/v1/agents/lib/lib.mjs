// Shared by the nodes of @blok/agent: reading an answer, ordering its messages, ending it.
import { createHash } from "node:crypto";

export const APPROVALS = "workflows/approvals/ask@1";
/** What a tool may answer the model with; the rest is cut, and the model is told so. */
const MAX_RESULT = 20_000;
/** Places a turn has for its messages: the model's own, then one per tool call. */
const PLACES = 1000;
const TURNS = 1000;

export function fail(code, message) {
  throw Object.assign(new Error(message), { code });
}

export const iso = (ctx) => new Date(ctx.now).toISOString();
export const idOf = (prefix, text) => `${prefix}_${createHash("sha256").update(String(text)).digest("hex").slice(0, 24)}`;

/** Where a message goes: the person's words are place 0 of turn 0, and the model's turns start at 1. */
export const seqOf = (answerNumber, turn, place = 0) => ((answerNumber * TURNS) + turn) * PLACES + place;

export async function answerOf(ctx, id) {
  const { rows } = await ctx.sql(`SELECT a.*, c.owner FROM blok_agent_answers a JOIN blok_agent_conversations c ON c.id = a.conversation_id
     WHERE a.id = $1`, [id]);
  if (!rows[0]) throw new Error(`There is no answer "${id}".`);
  return { ...rows[0], number: Number(rows[0].number), setup: JSON.parse(rows[0].setup_json) };
}

/** Keeps a message once: a step that runs again leaves the first one. `calls`: the ids of the tools it asks for. */
export function message(ctx, answer, seq, text, value, calls = []) {
  return {
    sql: `INSERT INTO blok_agent_messages (conversation_id, seq, answer_id, role, text, message_json, created_at)
          VALUES ($1, $2, $3, $4, $5, $6, $7) ON CONFLICT (conversation_id, seq) DO NOTHING`,
    params: [answer.conversation_id, seq, answer.id, value.role, text, JSON.stringify({ calls, message: value }), iso(ctx)],
  };
}

/** Ends an answer and gives the conversation back to the person; an ended one stays as it is. */
export function ending(ctx, answer, outcome, { text = "", reason = null } = {}) {
  return [
    {
      sql: `UPDATE blok_agent_answers SET status = 'ended', outcome = $1, reason = $2, text = $3, ended_at = $4
            WHERE id = $5 AND status = 'open'`,
      params: [outcome, reason, text, iso(ctx), answer.id],
    },
    {
      sql: "UPDATE blok_agent_conversations SET open_answer = NULL, updated_at = $1 WHERE id = $2 AND open_answer = $3",
      params: [iso(ctx), answer.conversation_id, answer.id],
    },
  ];
}

/**
 * What the guards said together. One that does not say `allowed: true` stops the text, so a guard
 * that is broken lets nothing through.
 */
export function judged(guards, results, text) {
  let said = text;
  for (const [index, guard] of guards.entries()) {
    const answer = results[index]?.output;
    if (answer?.allowed !== true) return { allowed: false, reason: answer?.reason || `Stopped by ${guard}.`, text };
    if (typeof answer.text === "string" && answer.text !== text) {
      if (said !== text && said !== answer.text) return { allowed: false, reason: "Two guards rewrote one text: let a single one do it.", text };
      said = answer.text;
    }
  }
  return { allowed: true, reason: null, text: said };
}

/** A tool's answer as the text a model reads. */
export function resultText(output) {
  const plain = typeof output === "string" ? output : null;
  const text = plain ?? JSON.stringify(output ?? null);
  return text.length <= MAX_RESULT ? text : `${text.slice(0, MAX_RESULT)}\n[The answer was longer and was cut here.]`;
}

export const toolMessage = (id, content, isError = false) => ({ role: "tool", toolCallId: id, content, ...(isError ? { isError } : {}) });
