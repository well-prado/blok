import { loadDeploy } from "../../../../lib/wiring/context.ts";
import { setPhase } from "../../../../lib/wiring/deploy.ts";

const skip = (reason: string) => ({ skip: true, mode: "none", reason });

export default async function execute(input: { deploy_id: string }, ctx: any) {
  const d = await loadDeploy(ctx, input.deploy_id);
  if (!d || !d.project) return skip("the deploy or its project is gone");
  if (d.status !== "queued") return skip(`the deploy is already ${d.status}`);
  const at = new Date().toISOString();
  if (d.superseded) {
    await ctx.sql("UPDATE cloud_deploys SET status = 'superseded', finished_at = $1 WHERE id = $2 AND status = 'queued'", [at, d.id]);
    return skip("a newer deploy of the project replaces it");
  }
  // The run id, for Studio: the step key is `<run id>:start`.
  const runId = typeof ctx.stepKey === "string" && ctx.stepKey.endsWith(":start") ? ctx.stepKey.slice(0, -6) : null;
  try {
    await ctx.sql([
      {
        sql: "UPDATE cloud_deploys SET status = 'building', phases_json = $1, run_id = $2 WHERE id = $3 AND status = 'queued'",
        params: [JSON.stringify(setPhase(d.phases, "build", "running", at)), runId, d.id],
        expect: { rows: 1 },
      },
      { sql: "UPDATE cloud_projects SET status = 'deploying' WHERE id = $1 AND current_deploy_id IS NULL", params: [d.project.id] },
    ]);
  } catch (e: any) {
    if (e?.code === "sql_expect_failed") return skip("another run took the deploy");
    throw e;
  }
  return { skip: false, mode: d.kind === "rollback" ? "rollback" : "build", reason: "" };
}
