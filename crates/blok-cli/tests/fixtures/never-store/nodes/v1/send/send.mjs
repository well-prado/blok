import { appendFileSync } from "node:fs";

// The project's folder: the server may be started from any other.
const sent = new URL("../../../sent.log", import.meta.url);

export default async function execute(input, ctx) {
  appendFileSync(sent, `${input.id} ${ctx.stepKey} ${input.text.length}\n`);
  if (input.ms) await new Promise((done) => setTimeout(done, input.ms));
  return { id: input.id, text: `${input.text}-SENT` };
}
