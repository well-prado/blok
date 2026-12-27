// Official @blok/agent, starting an answer (adapter: {{ADAPTER}}).
// Keeps what the person said and the agent as it is now: a deploy in the middle of an answer does not
// change its tools, and every later step reads them from here.
import { answerOf, ending, judged, message, seqOf } from "../lib/lib.mjs";

const MAX_TURNS = 10;
const MEMORY = 10;
const MAX_TOKENS = 4000;
const NAME = /[^a-zA-Z0-9_-]/g;

/** The schema the model sees: without the fields the app fills itself. */
function shown(schema, fixed) {
  const names = Object.keys(fixed ?? {});
  if (names.length === 0) return schema;
  const properties = Object.fromEntries(Object.entries(schema.properties ?? {}).filter(([name]) => !names.includes(name)));
  return { ...schema, properties, ...(schema.required ? { required: schema.required.filter((name) => !names.includes(name)) } : {}) };
}

/** Two tools with one name (two servers may each have a "search") would be one to the model. */
function unique(tools) {
  const taken = new Set();
  return tools.map((tool) => {
    let { name } = tool;
    for (let n = 2; taken.has(name); n += 1) name = `${tool.name.slice(0, 60)}_${n}`;
    taken.add(name);
    return { ...tool, name };
  });
}

/** Every tool the model may ask for, with what the app keeps to itself about each. */
function offered(input) {
  let card = 0;
  let source = 0;
  const tools = [];
  for (const tool of (input.tools ?? []).filter((t) => t.use !== "never")) {
    const common = { use: tool.use ?? "free", with: tool.with ?? {} };
    if (tool.workflow != null) {
      const says = input.cards[card++];
      const schema = tool.input ?? says.input;
      tools.push({
        ...common, name: (tool.name ?? says.name).replace(NAME, "_").slice(0, 64), description: tool.description ?? says.description,
        schema, shown: shown(schema, tool.with), workflow: tool.workflow, remote: null,
      });
      continue;
    }
    const found = input.lists[source++]?.output?.tools ?? [];
    for (const one of found.filter((t) => !tool.only || tool.only.includes(t.name))) {
      const schema = one.inputSchema ?? { type: "object" };
      tools.push({
        ...common, name: one.name.replace(NAME, "_").slice(0, 64), description: one.description ?? "",
        schema: null, shown: shown(schema, tool.with), workflow: tool.call, remote: one.name,
      });
    }
  }
  return unique(tools);
}

function setupOf(input) {
  return {
    agent: input.agent, model: input.model, instructions: input.instructions, tools: offered(input),
    approval: input.approval ?? null,
    guards: { tool: input.guards?.tool ?? [], output: input.guards?.output ?? [] },
    maxTurns: input.maxTurns ?? MAX_TURNS, memory: input.memory ?? MEMORY, maxTokens: input.maxTokens ?? MAX_TOKENS,
    maxCostNanos: input.maxCost == null ? null : Math.round(input.maxCost * 1e9),
  };
}

export default async function execute(input, ctx) {
  const answer = await answerOf(ctx, input.answer);
  const setup = setupOf(input);
  const said = judged(input.guards?.input ?? [], input.judged, input.text);
  await ctx.sql([
    { sql: "UPDATE blok_agent_answers SET setup_json = $1 WHERE id = $2", params: [JSON.stringify(setup), answer.id] },
    ...(said.allowed
      ? [message(ctx, answer, seqOf(answer.number, 0), said.text, { role: "user", content: said.text })]
      : ending(ctx, answer, "blocked", { reason: said.reason })),
  ]);
  return { turns: said.allowed ? Array.from({ length: setup.maxTurns }, (_, index) => index + 1) : [] };
}
