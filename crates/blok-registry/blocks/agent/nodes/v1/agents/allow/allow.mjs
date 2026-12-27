// Official @blok/agent, reading one tool call (adapter: {{ADAPTER}}).
// Finds the tool among the ones the agent was given and keeps the call in the trail.
import { answerOf, iso, message, toolMessage } from "../lib/lib.mjs";

const plain = (value) => value !== null && typeof value === "object" && !Array.isArray(value);

export default async function execute(input, ctx) {
  const answer = await answerOf(ctx, input.answer);
  const { tools, guards, agent } = answer.setup;
  const tool = tools.find((one) => one.name === input.name);
  // The app's own fields win over the model's.
  const given = plain(input.input) ? { ...input.input, ...tool?.with } : input.input;
  const refusal = tool ? null : `There is no tool "${input.name}".`;
  await ctx.sql([
    {
      sql: `INSERT INTO blok_agent_calls (answer_id, seq, conversation_id, tool, workflow, input_json, status, reason, created_at, ended_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10) ON CONFLICT (answer_id, seq) DO NOTHING`,
      params: [answer.id, input.seq, answer.conversation_id, input.name, tool?.workflow ?? null, JSON.stringify(given ?? null),
        tool ? "asked" : "refused", refusal, iso(ctx), tool ? null : iso(ctx)],
    },
    ...(tool ? [] : [message(ctx, answer, input.seq, "", toolMessage(input.id, refusal, true))]),
  ]);
  return {
    checks: tool ? [{ schema: tool.schema ?? { type: "object" }, value: given ?? null }] : [],
    guards: (tool ? guards.tool : []).map((workflow) => ({
      workflow,
      input: { stage: "tool", text: JSON.stringify(given), tool: tool.name, agent, conversation: answer.conversation_id, owner: answer.owner },
    })),
  };
}
