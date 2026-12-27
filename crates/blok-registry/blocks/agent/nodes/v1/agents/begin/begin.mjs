// Official @blok/agent, what the model reads in one turn (adapter: {{ADAPTER}}). Reads only.
import { answerOf, toolMessage } from "../lib/lib.mjs";

/** The last things the person said and all that followed, in order. */
async function remembered(ctx, answer) {
  const { rows } = await ctx.sql(
    `SELECT role, message_json FROM blok_agent_messages WHERE conversation_id = $1 AND seq >= COALESCE((
       SELECT MIN(s.seq) FROM (SELECT seq FROM blok_agent_messages WHERE conversation_id = $1 AND role = 'user'
                               ORDER BY seq DESC LIMIT $2) s), 0) ORDER BY seq`,
    [answer.conversation_id, answer.setup.memory]);
  return rows.map((row) => JSON.parse(row.message_json));
}

/** A model refuses a tool call without its answer: a run that was stopped may have left some. */
function whole(messages) {
  const out = [];
  let open = [];
  const close = () => {
    out.push(...open.map((id) => toolMessage(id, "This was stopped before it ended.", true)));
    open = [];
  };
  for (const { calls, message } of messages) {
    if (message.role === "tool") {
      open = open.filter((id) => id !== message.toolCallId);
    } else {
      close();
      open = calls;
    }
    out.push(message);
  }
  close();
  return out;
}

export default async function execute(input, ctx) {
  const answer = await answerOf(ctx, input.answer);
  const { setup } = answer;
  const { rows: [spent] } = await ctx.sql("SELECT cost_nanos FROM blok_agent_conversations WHERE id = $1", [answer.conversation_id]);
  const over = setup.maxCostNanos !== null && Number(spent.cost_nanos) >= setup.maxCostNanos;
  // Providers refuse an empty list of tools: without any, the field is left out.
  const tools = setup.tools.map((tool) => ({ name: tool.name, description: tool.description, inputSchema: tool.shown }));
  return {
    ...(tools.length > 0 ? { tools } : {}),
    stop: over ? "This conversation reached its limit of cost." : null,
    model: setup.model,
    system: setup.instructions,
    messages: whole(await remembered(ctx, answer)),
    maxTokens: setup.maxTokens,
  };
}
