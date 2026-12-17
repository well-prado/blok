import { seal } from "../../../../lib/seal.ts";
import { hex, loadDeploy, pgServer, rootKey, tenantDb } from "../../../../lib/wiring/context.ts";
import { fail, setPhase } from "../../../../lib/wiring/deploy.ts";

const skip = (reason: string) => ({ skip: true, mode: "none", reason });

/**
 * Takes a queued deploy: marks it building, and writes once what every later step only reads
 * (the project's JWT secret, its database row with a sealed password; a rollback's image). The
 * later steps call Azure, GitHub and Postgres, so they write nothing (ADR 0027 §4).
 */
export default async function execute(input: { deploy_id: string }, ctx: any) {
  const d = await loadDeploy(ctx, input.deploy_id);
  if (!d || !d.project) return skip("the deploy or its project is gone");
  if (d.status !== "queued") return skip(`the deploy is already ${d.status}`);
  const at = new Date().toISOString();
  if (d.superseded) {
    await ctx.sql("UPDATE cloud_deploys SET status = 'superseded', finished_at = $1 WHERE id = $2 AND status = 'queued'", [at, d.id]);
    return skip("a newer deploy of the project replaces it");
  }
  const server = pgServer(ctx, d.settings.plan);
  const [db, target] = await ctx.sql([
    { sql: "SELECT server FROM cloud_databases WHERE project_id = $1", params: [d.project.id] },
    { sql: "SELECT image, image_digest, detection_json FROM cloud_deploys WHERE id = $1", params: [d.rollback_of ?? ""] },
  ]);
  if (db.rows[0] && db.rows[0].server !== server.host) {
    fail("plan_change_unsupported", `The database lives on ${db.rows[0].server}; moving a deployed project to another plan is not supported yet.`);
  }
  let phases = setPhase(d.phases, "build", "running", at);
  let image: Record<string, unknown> = {};
  if (d.kind === "rollback") {
    const t = target.rows[0];
    if (!t?.image) fail("rollback_target_missing", "The deploy to roll back to has no image any more.");
    phases = setPhase(setPhase(d.phases, "build", "skipped", at), "start", "running", at);
    image = { image: t.image, image_digest: t.image_digest, detection_json: t.detection_json };
  }
  const key = await rootKey(ctx);
  // The run id, for Studio: the step key is `<run id>:start`.
  const runId = typeof ctx.stepKey === "string" && ctx.stepKey.endsWith(":start") ? ctx.stepKey.slice(0, -6) : null;
  const cols = Object.keys(image);
  try {
    await ctx.sql([
      {
        sql: `UPDATE cloud_deploys SET status = 'building', phases_json = $1, run_id = $2${cols.map((c, i) => `, ${c} = $${i + 4}`).join("")}
              WHERE id = $3 AND status = 'queued'`,
        params: [JSON.stringify(phases), runId, d.id, ...cols.map((c) => image[c])],
        expect: { rows: 1 },
      },
      { sql: "UPDATE cloud_projects SET status = 'deploying' WHERE id = $1 AND current_deploy_id IS NULL", params: [d.project.id] },
      { sql: "UPDATE cloud_projects SET jwt_sealed = $1 WHERE id = $2 AND jwt_sealed IS NULL", params: [await seal(key, hex(32)), d.project.id] },
      {
        sql: "INSERT INTO cloud_databases (project_id, server, db_name, role, password_sealed) VALUES ($1, $2, $3, $3, $4) ON CONFLICT (project_id) DO NOTHING",
        params: [d.project.id, server.host, tenantDb(d.project.slug), await seal(key, hex(16))],
      },
    ]);
  } catch (e: any) {
    if (e?.code === "sql_expect_failed") return skip("another run took the deploy");
    throw e;
  }
  return { skip: false, mode: d.kind === "rollback" ? "rollback" : "build", reason: "" };
}
