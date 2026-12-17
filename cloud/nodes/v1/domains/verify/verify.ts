import { audit, hex } from "../../../../lib/wiring/context.ts";
import { fail } from "../../../../lib/wiring/deploy.ts";
import { view } from "../add/add.ts";

/** Marks the domain verifying and queues the durable check, certificate and binding (workflows/domains/run). */
export default async function execute(input: { actor: string; project_id: string; host: string }, ctx: any) {
  const host = String(input.host ?? "").toLowerCase();
  const { rows } = await ctx.sql("SELECT * FROM cloud_domains WHERE host = $1 AND project_id = $2", [host, input.project_id]);
  if (!rows[0]) fail("not_found", "The project has no such domain.");
  if (["verifying", "issuing"].includes(rows[0].status)) return view(rows[0]);
  await ctx.sql([
    {
      sql: "UPDATE cloud_domains SET status = 'verifying', error = NULL WHERE host = $1 AND status = $2",
      params: [host, rows[0].status],
      expect: { rows: 1 },
    },
    {
      sql: "INSERT INTO blok_dispatch (id, queue, payload_json, status, claimed_by, lease_until_ms, attempts, created_at_ms) VALUES ($1, 'domains', $2, 'pending', NULL, NULL, 0, $3)",
      params: [`job_dom_${hex(8)}`, JSON.stringify({ project_id: input.project_id, host }), Date.now()],
    },
    audit(input.actor, "domain.verify", host, { project_id: input.project_id }),
  ]);
  return view({ ...rows[0], status: "verifying", error: null });
}
