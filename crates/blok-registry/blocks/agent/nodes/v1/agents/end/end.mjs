// Official @blok/agent, how an answer ended (adapter: {{ADAPTER}}). With `failed`, it is the undo of
// a run that failed or was stopped: the conversation goes back to the person.
import { answerOf, ending, iso } from "../lib/lib.mjs";

export default async function execute(input, ctx) {
  if (input.failed) {
    const open = await answerOf(ctx, input.answer);
    await ctx.sql([
      ...ending(ctx, open, "failed", { reason: "The run failed or was stopped." }),
      {
        sql: `UPDATE blok_agent_calls SET status = 'failed', reason = 'The run failed or was stopped.', ended_at = $1
              WHERE answer_id = $2 AND status IN ('asked', 'running')`,
        params: [iso(ctx), open.id],
      },
    ]);
  }
  const answer = await answerOf(ctx, input.answer);
  const { rows: [conversation] } = await ctx.sql("SELECT cost_nanos FROM blok_agent_conversations WHERE id = $1", [answer.conversation_id]);
  const { rows: calls } = await ctx.sql("SELECT tool, input_json, status FROM blok_agent_calls WHERE answer_id = $1 ORDER BY seq", [answer.id]);
  return {
    answer: answer.id,
    conversation: answer.conversation_id,
    outcome: answer.outcome ?? "failed",
    text: answer.text,
    reason: answer.reason,
    turns: Number(answer.turns),
    calls: calls.map((call) => ({ tool: call.tool, input: JSON.parse(call.input_json), status: call.status })),
    costNanos: Number(conversation.cost_nanos),
  };
}
