// Official @blok/agent, closing one turn (adapter: {{ADAPTER}}): another one, or the answer.
import { answerOf, ending, judged, seqOf } from "../lib/lib.mjs";

const WITHHELD = "[This answer was withheld.]";

export default async function execute(input, ctx) {
  const answer = await answerOf(ctx, input.answer);
  if (answer.status !== "open") return { done: true };
  if (input.calls > 0) {
    if (input.turn < answer.setup.maxTurns) return { done: false };
    const reason = `The agent asked for tools ${input.turn} times and had not answered yet.`;
    await ctx.sql(ending(ctx, answer, "too_many_turns", { reason }));
    return { done: true };
  }
  const said = judged(answer.setup.guards.output, input.judged, input.text);
  const text = said.allowed ? said.text : "";
  if (said.allowed && text.trim() === "") {
    await ctx.sql(ending(ctx, answer, "failed", { reason: "The model answered with no text. A larger maxTokens may help." }));
    return { done: true };
  }
  const statements = said.allowed ? ending(ctx, answer, "answered", { text }) : ending(ctx, answer, "blocked", { reason: said.reason });
  const seq = seqOf(answer.number, input.turn);
  statements.push({ sql: "UPDATE blok_agent_messages SET text = $1 WHERE conversation_id = $2 AND seq = $3", params: [text, answer.conversation_id, seq] });
  if (!said.allowed || text !== input.text) {
    // The model remembers what the person was given, not what was stopped.
    const heard = { calls: [], message: { role: "assistant", content: said.allowed ? text : WITHHELD } };
    statements.push({
      sql: "UPDATE blok_agent_messages SET message_json = $1 WHERE conversation_id = $2 AND seq = $3",
      params: [JSON.stringify(heard), answer.conversation_id, seq],
    });
  }
  await ctx.sql(statements);
  return { done: true };
}
