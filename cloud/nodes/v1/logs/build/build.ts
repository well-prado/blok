import { readLog, runLogLink } from "../../../../lib/azure/acr.ts";
import { useAzure } from "../../../../lib/wiring/context.ts";
import { fail } from "../../../../lib/wiring/deploy.ts";

/** The ACR build log from byte `after`; `done` once the deploy is past its build. */
export default async function execute(input: { deploy_id: string; after?: string | number }, ctx: any) {
  const { rows } = await ctx.sql("SELECT status, acr_run_id, log_link FROM cloud_deploys WHERE id = $1", [input.deploy_id]);
  const d = rows[0];
  if (!d) fail("not_found", "No such deploy.");
  const after = Math.max(0, Math.floor(Number(input.after) || 0));
  // Read before the log: a build that ended is done only once everything it wrote is in the log.
  const done = !["queued", "building"].includes(d.status);
  if (!d.acr_run_id) return { text: "", next: after, done };
  useAzure(ctx);
  // The stored link is a SAS that expires; on any failure, ask ACR for a fresh one.
  const chunk = await readLog(d.log_link ?? "", after).catch(async () => readLog(await runLogLink(d.acr_run_id), after));
  return { text: chunk.text, next: chunk.nextByte, done };
}
