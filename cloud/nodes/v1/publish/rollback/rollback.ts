import { audit, hex } from "../../../../lib/wiring/context.ts";
import { fail } from "../../../../lib/wiring/deploy.ts";

const PHASES = ["build", "start", "live"].map((name) => ({ name, status: "pending", started_at: null, finished_at: null }));

/** Queues a deploy of kind `rollback`: deploy n's image and settings, as a new deploy. */
export default async function execute(input: { actor: string; project_id: string; deploy_n: number }, ctx: any) {
  const n = Number(input.deploy_n);
  if (!Number.isInteger(n) || n < 1) fail("invalid_input", "deploy_n must be a deploy number.");
  const [project, target, last] = await ctx.sql([
    { sql: "SELECT id FROM cloud_projects WHERE id = $1", params: [input.project_id] },
    { sql: "SELECT * FROM cloud_deploys WHERE project_id = $1 AND n = $2", params: [input.project_id, n] },
    { sql: "SELECT MAX(n) AS n FROM cloud_deploys WHERE project_id = $1", params: [input.project_id] },
  ]);
  if (!project.rows[0]) fail("not_found", "No such project.");
  const t = target.rows[0];
  if (!t) fail("not_found", `The project has no deploy #${n}.`);
  if (!t.image) fail("not_rollbackable", `Deploy #${n} never built an image.`);

  const id = `dep_${hex(8)}`;
  const next = Number(last.rows[0]?.n ?? 0) + 1;
  const at = new Date().toISOString();
  await ctx.sql([
    {
      sql: `INSERT INTO cloud_deploys (id, project_id, n, kind, sha, message, branch, status, phases_json, image, image_digest,
              settings_json, detection_json, rollback_of, created_at)
            VALUES ($1, $2, $3, 'rollback', $4, $5, $6, 'queued', $7, $8, $9, $10, $11, $12, $13)`,
      params: [id, input.project_id, next, t.sha, `Rollback to #${n}`, t.branch, JSON.stringify(PHASES), t.image, t.image_digest, t.settings_json, t.detection_json, t.id, at],
    },
    {
      // The host's queue: the deploy job (workflows/deploys/run) takes it, one job per deploy.
      sql: "INSERT INTO blok_dispatch (id, queue, payload_json, status, claimed_by, lease_until_ms, attempts, created_at_ms) VALUES ($1, 'deploys', $2, 'pending', NULL, NULL, 0, $3)",
      params: [`job_${id}`, JSON.stringify({ deploy_id: id }), Date.now()],
    },
    audit(input.actor, "deploy.rollback", id, { project_id: input.project_id, n: next, to: n }),
  ]);
  return { deploy_id: id, n: next };
}
