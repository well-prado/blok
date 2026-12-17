import { audit } from "../../../../lib/wiring/context.ts";

type Input = { actor?: string; project_id: string; host: string; from?: string; status?: string; error?: string; cert_id?: string };

/**
 * Stores what domains/check, domains/issue or domains/remove answered: the domain's new status
 * (only while it is still in `from`), or its row gone when it was removed.
 */
export default async function execute(input: Input, ctx: any) {
  if (!input.status) return { recorded: false };
  if (input.status === "removed") {
    await ctx.sql([
      { sql: "DELETE FROM cloud_domains WHERE host = $1 AND project_id = $2", params: [input.host, input.project_id] },
      audit(input.actor ?? "system", "domain.remove", input.host, { project_id: input.project_id }),
    ]);
    return { recorded: true };
  }
  const { rowsAffected } = await ctx.sql(
    "UPDATE cloud_domains SET status = $1, error = $2, cert_id = COALESCE($3, cert_id) WHERE host = $4 AND project_id = $5 AND status = $6",
    [input.status, input.error || null, input.cert_id || null, input.host, input.project_id, input.from ?? ""],
  );
  return { recorded: Number(rowsAffected ?? 0) > 0 };
}
