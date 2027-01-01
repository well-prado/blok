import { appendFileSync, existsSync } from "node:fs";

export default async function execute(input) {
  const asked = new URL(`../../../shaky-${input.id}`, import.meta.url);
  if (!existsSync(asked)) {
    appendFileSync(asked, "once");
    const err = new Error("The provider is away.");
    err.code = "away";
    throw err;
  }
  return { ok: true };
}
