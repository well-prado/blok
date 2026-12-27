// Official @blok/agent, keeping what a tool answered (adapter: {{ADAPTER}}). A tool that failed is
// an answer too: the model reads why and may try something else.
import { answerOf, iso, message, resultText, toolMessage } from "../lib/lib.mjs";

const MAX_ERROR = 500;

export default async function execute(input, ctx) {
  const ran = input.ran?.[0];
  if (!ran && input.error == null) return { kept: false };
  const answer = await answerOf(ctx, input.answer);
  const failed = input.error != null;
  // "Child run "..." ended failed: <the tool's own error>"
  const why = failed ? (input.error.split(/ ended [a-z]+: /).at(-1) || "no reason given").slice(0, MAX_ERROR) : null;
  const content = failed ? `The tool failed: ${why}` : resultText(ran.output);
  await ctx.sql([
    {
      sql: "UPDATE blok_agent_calls SET status = $1, reason = $2, ended_at = $3 WHERE answer_id = $4 AND seq = $5 AND status = 'running'",
      params: [failed ? "failed" : "done", why, iso(ctx), answer.id, input.seq],
    },
    message(ctx, answer, input.seq, "", toolMessage(input.id, content, failed)),
  ]);
  return { kept: true };
}
