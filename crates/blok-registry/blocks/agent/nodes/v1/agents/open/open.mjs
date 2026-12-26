// Official @blok/agent, taking a conversation for one answer (adapter: {{ADAPTER}}).
// A retried step finds its answer by `ctx.stepKey`.
import { fail, idOf, iso } from "../lib/lib.mjs";

/** Takes the conversation for this answer, or says why it cannot. */
async function take(ctx, id, answerId, input) {
  const now = iso(ctx);
  await ctx.sql(
    `INSERT INTO blok_agent_conversations (id, agent, owner, created_at, updated_at) VALUES ($1, $2, $3, $4, $4)
     ON CONFLICT (id) DO NOTHING`, [id, input.agent, input.owner ?? null, now]);
  const { rows: [found] } = await ctx.sql(
    `UPDATE blok_agent_conversations SET open_answer = $1, answers = answers + 1, updated_at = $2
     WHERE id = $3 AND agent = $4 AND open_answer IS NULL AND COALESCE(owner, '') = $5 RETURNING answers`,
    [answerId, now, id, input.agent, input.owner ?? ""]);
  if (found) return Number(found.answers);
  const { rows: [kept] } = await ctx.sql("SELECT agent, owner FROM blok_agent_conversations WHERE id = $1", [id]);
  if (kept.agent !== input.agent || (kept.owner ?? "") !== (input.owner ?? "")) {
    fail("not_found", "This conversation belongs to somebody else, or to another agent.");
  }
  return fail("busy", "The agent is still answering in this conversation.");
}

export default async function execute(input, ctx) {
  const seed = ctx.stepKey ?? `${ctx.now}:${Math.random()}`;
  const id = idOf("ans", seed);
  const { rows: [before] } = await ctx.sql("SELECT conversation_id FROM blok_agent_answers WHERE id = $1", [id]);
  if (before) return { answer: id, conversation: before.conversation_id };
  const conversation = input.conversation ?? idOf("conv", seed);
  const number = await take(ctx, conversation, id, input);
  await ctx.sql(
    `INSERT INTO blok_agent_answers (id, step_key, run_id, conversation_id, number, status, setup_json, created_at)
     VALUES ($1, $2, $3, $4, $5, 'open', '{}', $6)`, [id, ctx.stepKey, ctx.runId ?? "", conversation, number, iso(ctx)]);
  return { answer: id, conversation };
}
