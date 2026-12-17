import { recordable } from "../../../../lib/wiring/context.ts";
import { setPhase } from "../../../../lib/wiring/deploy.ts";

type Input = { deploy_id: string; stage: "released" | "live"; skip?: boolean; revision?: string; url?: string };

/**
 * Records what publish/release put (the deploy is starting, on that revision) or what
 * publish/ready saw answer (the deploy is live, the one before it superseded, the project running).
 */
export default async function execute(input: Input, ctx: any) {
  const released = input.stage === "released";
  const d = await recordable(ctx, input.deploy_id, released ? "building" : "starting");
  if (!d || input.skip) return { recorded: false };
  if (released) {
    await ctx.sql([
      { sql: "UPDATE cloud_deploys SET status = 'starting', revision = $1 WHERE id = $2 AND status = 'building'", params: [input.revision || null, d.id] },
    ]);
    return { recorded: true };
  }
  const at = new Date().toISOString();
  const phases = setPhase(setPhase(d.phases, "start", "done", at), "live", "done", at);
  await ctx.sql([
    {
      sql: "UPDATE cloud_deploys SET status = 'live', phases_json = $1, revision = $2, finished_at = $3 WHERE id = $4 AND status = 'starting'",
      params: [JSON.stringify(phases), input.revision || d.revision, at, d.id],
    },
    { sql: "UPDATE cloud_deploys SET status = 'superseded' WHERE project_id = $1 AND status = 'live' AND id <> $2", params: [d.project.id, d.id] },
    { sql: "UPDATE cloud_projects SET status = 'running', url = $1, current_deploy_id = $2 WHERE id = $3", params: [input.url, d.id, d.project.id] },
  ]);
  return { recorded: true };
}
