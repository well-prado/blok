import { setStatus } from "../../../../lib/github/repos.ts";
import { githubToken, loadDeploy } from "../../../../lib/wiring/context.ts";
import { failPhases } from "../../../../lib/wiring/deploy.ts";

type Input = { deploy_id: string; step: string; error?: string; public_url?: string };

export default async function execute(input: Input, ctx: any) {
  const d = await loadDeploy(ctx, input.deploy_id);
  if (!d || !["queued", "building", "starting"].includes(d.status)) return { marked: false };
  // An error a node did not declare reads "<node> failed with …, which its contract does not declare: <message>".
  const error = String(input.error ?? "").replace(/^.*which its contract does not declare: /s, "").slice(0, 2000);
  const at = new Date().toISOString();
  const phases = failPhases(d.phases, at).map((p) => (p.status === "failed" ? { ...p, error } : p));
  await ctx.sql([
    {
      sql: "UPDATE cloud_deploys SET status = 'failed', failed_step = $1, phases_json = $2, finished_at = $3 WHERE id = $4 AND status IN ('queued', 'building', 'starting')",
      params: [input.step, JSON.stringify(phases), at, d.id],
    },
    { sql: "UPDATE cloud_projects SET status = 'failed' WHERE id = $1 AND current_deploy_id IS NULL", params: [d.project_id] },
  ]);
  if (d.project && d.sha && input.public_url) {
    const gh = await githubToken(ctx, d.project.repo, d.project.installation_id).catch(() => null);
    const target = `${input.public_url}/projects/${d.project.id}`;
    if (gh?.app) await setStatus(d.project.repo, d.sha, "failure", `Deploy #${d.n} failed at ${input.step}`, target, gh.token).catch(() => {});
  }
  return { marked: true };
}
