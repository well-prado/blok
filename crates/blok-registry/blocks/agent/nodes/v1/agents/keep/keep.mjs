// Official @blok/agent, keeping what the model answered in one turn (adapter: {{ADAPTER}}).
// What it asked for comes from the agent kept in the database, never from the model's words: a call
// carries the tool's workflow and whether a person must allow it.
import { answerOf, ending, message, seqOf } from "../lib/lib.mjs";

const MAX_CALLS = 100;

const spoken = (reply) => reply.message ?? {
  role: "assistant", content: reply.text, ...(reply.toolCalls?.length > 0 ? { toolCalls: reply.toolCalls } : {}),
};

export default async function execute(input, ctx) {
  const answer = await answerOf(ctx, input.answer);
  if (input.reply == null) {
    await ctx.sql(ending(ctx, answer, "budget_exceeded", { reason: input.stop ?? null }));
    return { conversation: answer.conversation_id, asked: 0, text: "", calls: [], guards: [] };
  }
  const { reply } = input;
  const unpriced = answer.setup.maxCostNanos !== null && input.priced !== true;
  if (unpriced) await ctx.sql(ending(ctx, answer, "failed", { reason: `maxCost needs the price of ${answer.setup.model} in blok.json ai.prices.` }));
  const calls = reply.stopReason === "tool_use" && !unpriced ? (reply.toolCalls ?? []).slice(0, MAX_CALLS) : [];
  // Every call it wrote down needs an answer later, the ones that will not run too.
  const asked = (reply.toolCalls ?? []).map((call) => call.id);
  const seq = seqOf(answer.number, input.turn);
  const [first] = await ctx.sql([
    message(ctx, answer, seq, calls.length > 0 ? reply.text : "", spoken(reply), asked),
    { sql: "UPDATE blok_agent_answers SET turns = $1 WHERE id = $2 AND turns < $1", params: [input.turn, answer.id] },
  ]);
  if (first.rowsAffected === 1) {
    await ctx.sql(
      `UPDATE blok_agent_conversations SET cost_nanos = cost_nanos + $1, input_tokens = input_tokens + $2,
         output_tokens = output_tokens + $3 WHERE id = $4`,
      [input.costNanos ?? 0, reply.usage?.input ?? 0, reply.usage?.output ?? 0, answer.conversation_id]);
  }
  const { agent, guards } = answer.setup;
  return {
    conversation: answer.conversation_id,
    asked: calls.length,
    text: reply.text,
    calls: calls.map((call, index) => ({ answer: answer.id, seq: seq + index + 1, id: call.id, name: call.name, input: call.input ?? {} })),
    guards: calls.length > 0 || unpriced ? [] : guards.output.map((workflow) => ({
      workflow, input: { stage: "output", text: reply.text, tool: null, agent, conversation: answer.conversation_id, owner: answer.owner },
    })),
  };
}
