// Official @blok/agent, reading what a step asks of the agent (adapter: {{ADAPTER}}). Pure.
import { APPROVALS, fail } from "../lib/lib.mjs";

const asInput = (stage, input) => ({
  stage, text: input.text, tool: null, agent: input.agent, conversation: input.conversation ?? null, owner: input.owner ?? null,
});

function checkTool(tool) {
  if ((tool.workflow == null) === (tool.from == null)) {
    fail("invalid_input", 'A tool names either a "workflow", or "from" and "call" for a list made while the app runs.');
  }
  if (tool.from != null && tool.call == null) fail("invalid_input", `The tools of ${tool.from} need "call", the workflow that runs one.`);
}

export default function execute(input) {
  if (input.text.trim() === "") fail("invalid_input", "text is what the person said.");
  const tools = (input.tools ?? []).filter((tool) => tool.use !== "never");
  tools.forEach(checkTool);
  const asks = tools.some((tool) => tool.use === "ask");
  if (asks && !input.approval?.approvers?.length) {
    fail("invalid_input", 'A tool with "use": "ask" needs approval.approvers, the people who decide.');
  }
  const listed = tools.filter((tool) => tool.workflow != null).map((tool) => tool.workflow);
  const callers = tools.filter((tool) => tool.from != null).map((tool) => tool.call);
  const guards = { input: input.guards?.input ?? [], tool: input.guards?.tool ?? [], output: input.guards?.output ?? [] };
  return {
    tools: listed,
    // Asked for with the tools, so a name that is wrong is said before the model costs anything.
    needed: [...new Set([...callers, ...(asks ? [APPROVALS] : []), ...guards.input, ...guards.tool, ...guards.output])],
    sources: tools.filter((tool) => tool.from != null).map((tool) => ({ workflow: tool.from, input: {} })),
    guards: guards.input.map((workflow) => ({ workflow, input: asInput("input", input) })),
  };
}
