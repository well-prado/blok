import { fail } from "../../../../lib/wiring/deploy.ts";

/** The next wakes the clock planned for a Hibernate project (crons and waiting runs), soonest first. */
export default async function execute(input: { project_id: string; limit?: string | number }, ctx: any) {
  const limit = Math.min(Math.max(Math.floor(Number(input.limit) || 3), 1), 50);
  const [project, wakes] = await ctx.sql([
    { sql: "SELECT id FROM cloud_projects WHERE id = $1", params: [input.project_id] },
    {
      sql: `SELECT at, kind, target, reason FROM cloud_wakes WHERE project_id = $1 AND woke_at IS NULL AND at >= $2
            ORDER BY at, target LIMIT ${limit}`,
      params: [input.project_id, new Date().toISOString()],
    },
  ]);
  if (!project.rows[0]) fail("not_found", "No such project.");
  return { wakes: wakes.rows.map((w: any) => ({ at: w.at, kind: w.kind, target: w.target, reason: w.reason ?? "" })) };
}
