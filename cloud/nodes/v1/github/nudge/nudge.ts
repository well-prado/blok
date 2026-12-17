import { getRef } from "../../../../lib/github/repos.ts";
import { parsePush } from "../../../../lib/github/webhook.ts";
import { githubToken } from "../../../../lib/wiring/context.ts";
import { shouldDeploy } from "../../../../lib/wiring/deploy.ts";

/**
 * A push webhook is a nudge, never trusted (panel-v1.md §4): for each project on the pushed
 * repository and branch, read the head with our own token, and deploy it only when it is not
 * what runs or is already on its way. The pushed `after` sha is ignored.
 */
export default async function execute(input: { event?: unknown }, ctx: any) {
  const push = parsePush(input.event);
  const deploy: { project_id: string; sha: string; message: string }[] = [];
  const skipped: { project_id: string; reason: string }[] = [];
  if (!push) return { deploy, skipped };
  const { rows } = await ctx.sql(
    "SELECT id, repo, branch, installation_id, current_deploy_id FROM cloud_projects WHERE LOWER(repo) = LOWER($1) AND branch = $2 ORDER BY id",
    [push.repo, push.branch],
  );
  for (const p of rows) {
    try {
      const gh = await githubToken(ctx, p.repo, p.installation_id);
      const head = await getRef(p.repo, p.branch, gh.token);
      const deploys = await ctx.sql(
        "SELECT id, sha, status FROM cloud_deploys WHERE project_id = $1 AND (status IN ('queued', 'building', 'starting') OR id = $2)",
        [p.id, p.current_deploy_id ?? ""],
      );
      if (shouldDeploy(head.sha, deploys.rows, p.current_deploy_id)) {
        deploy.push({ project_id: p.id, sha: head.sha, message: head.message.split("\n")[0]!.slice(0, 500) });
      } else {
        skipped.push({ project_id: p.id, reason: `${head.sha.slice(0, 7)} is live or on its way` });
      }
    } catch (e: any) {
      skipped.push({ project_id: p.id, reason: `could not read the branch head: ${String(e?.message ?? e).slice(0, 200)}` });
    }
  }
  return { deploy, skipped };
}
