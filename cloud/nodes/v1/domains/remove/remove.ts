import { ArmError } from "../../../../lib/azure/arm.ts";
import { removeDomain } from "../../../../lib/azure/domains.ts";
import { appName, useAzure } from "../../../../lib/wiring/context.ts";
import { fail } from "../../../../lib/wiring/deploy.ts";

/** Unbinds the host and deletes its certificate. Reads only; domains/record deletes the row after. */
export default async function execute(input: { project_id: string; host: string }, ctx: any) {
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
  return { host, status: "removed" };
}
