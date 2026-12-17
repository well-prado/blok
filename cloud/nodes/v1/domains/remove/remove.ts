import { ArmError } from "../../../../lib/azure/arm.ts";
import { removeDomain } from "../../../../lib/azure/domains.ts";
import { appName, audit, useAzure } from "../../../../lib/wiring/context.ts";
import { fail } from "../../../../lib/wiring/deploy.ts";

/** Unbinds the host, deletes its certificate, then its row. */
export default async function execute(input: { actor: string; project_id: string; host: string }, ctx: any) {
  const host = String(input.host ?? "").toLowerCase();
  const { rows } = await ctx.sql(
    "SELECT p.slug FROM cloud_domains d JOIN cloud_projects p ON p.id = d.project_id WHERE d.host = $1 AND d.project_id = $2",
    [host, input.project_id],
  );
  if (!rows[0]) fail("not_found", "The project has no such domain.");
  useAzure(ctx);
  await removeDomain(appName(rows[0].slug), host).catch((e) => {
    if (!(e instanceof ArmError && e.status === 404)) throw e;
  });
  await ctx.sql([
    { sql: "DELETE FROM cloud_domains WHERE host = $1 AND project_id = $2", params: [host, input.project_id] },
    audit(input.actor, "domain.remove", host, { project_id: input.project_id }),
  ]);
  return { host, deleted: true };
}
