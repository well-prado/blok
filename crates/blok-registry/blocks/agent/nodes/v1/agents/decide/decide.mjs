// Official @blok/agent, whether one tool call may run (adapter: {{ADAPTER}}).
// Called twice: before anybody is asked (`people` null), and after. Only the trail and the agent
// kept in the database decide; nothing the model or the person wrote can.
import { answerOf, iso, judged, message, toolMessage } from "../lib/lib.mjs";

const NOTHING = { questions: [], runs: [] };
/** What a person can be shown. More than this is refused: nobody allows what they did not see. */
const MAX_SHOWN = 8000;

/** One line per field: a text with line breaks is quoted, so it cannot pass for another field. */
function lines(given) {
  const line = (value) => (typeof value === "string" && !/[\p{Cc}\u2028\u2029]/u.test(value) ? value : JSON.stringify(value));
  return Object.entries(given).map(([name, value]) => `${line(name)}: ${line(value)}`).join("\n");
}

async function refuse(ctx, answer, input, why, by = null) {
  await ctx.sql([
    {
      sql: "UPDATE blok_agent_calls SET status = 'refused', reason = $1, decided_by = $2, ended_at = $3 WHERE answer_id = $4 AND seq = $5",
      params: [why, by, iso(ctx), answer.id, input.seq],
    },
    message(ctx, answer, input.seq, "", toolMessage(input.id, why, true)),
  ]);
  return NOTHING;
}

function question(answer, tool, given) {
  const { approval, agent } = answer.setup;
  return {
    title: `${agent}: ${tool.name}`.slice(0, 300),
    details: `${lines(given)}\n\n${tool.description.slice(0, 1000)}`,
    kind: "decision", form: null, requestedBy: answer.owner,
    approvers: approval.approvers, channels: approval.channels ?? null, expiresIn: approval.expiresIn ?? "1d",
    remindAfter: approval.remindAfter ?? null, onExpire: approval.onExpire ?? "refuse", escalateTo: approval.escalateTo ?? null,
  };
}

function notAllowed(said) {
  if (said === null) return "This needs a person to allow it, and nobody could be asked.";
  if (said.by === null) return "Nobody allowed this in time.";
  return `A person refused this${said.comment ? `: ${said.comment}` : "."}`;
}

export default async function execute(input, ctx) {
  const answer = await answerOf(ctx, input.answer);
  const { rows: [call] } = await ctx.sql("SELECT * FROM blok_agent_calls WHERE answer_id = $1 AND seq = $2", [answer.id, input.seq]);
  if (call.status === "refused") return NOTHING;
  const { tools, guards } = answer.setup;
  const tool = tools.find((one) => one.name === call.tool);
  const given = JSON.parse(call.input_json);
  if (input.people == null) {
    const [fit] = input.fits ?? [];
    if (fit?.valid !== true) {
      const problems = fit?.errors.map((p) => `${p.path} ${p.message}`.trim()).join("; ") ?? "its schema cannot be checked";
      return refuse(ctx, answer, input, `The input does not fit: ${problems}`);
    }
    const said = judged(guards.tool, input.judged ?? [], call.input_json);
    if (!said.allowed || said.text !== call.input_json) return refuse(ctx, answer, input, said.reason ?? "A guard stopped this.");
    if (tool.use === "ask" && lines(given).length > MAX_SHOWN) {
      return refuse(ctx, answer, input, "The input is too long to show to the person who decides. Make it shorter.");
    }
    return { questions: tool.use === "ask" ? [{ workflow: "workflows/approvals/ask@1", input: question(answer, tool, given) }] : [], runs: [] };
  }
  const said = input.people[0]?.output ?? null;
  if (tool.use === "ask" && said?.approved !== true) return refuse(ctx, answer, input, notAllowed(said), said?.by ?? null);
  await ctx.sql("UPDATE blok_agent_calls SET status = 'running', decided_by = $1 WHERE answer_id = $2 AND seq = $3 AND status = 'asked'",
    [said?.by ?? null, answer.id, input.seq]);
  const passed = tool.remote === null ? given : { name: tool.remote, arguments: given };
  return { questions: [], runs: [{ workflow: tool.workflow, input: passed }] };
}
