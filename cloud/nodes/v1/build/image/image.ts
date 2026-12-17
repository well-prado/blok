import { recordable } from "../../../../lib/wiring/context.ts";
import { setPhase } from "../../../../lib/wiring/deploy.ts";

type Input = {
  deploy_id: string;
  stage: "started" | "built";
  skip?: boolean;
  sha?: string;
  message?: string;
  acr_run_id?: string;
  log_link?: string;
  detection?: unknown;
  image?: string;
  digest?: string;
};

/**
 * Records the image build that build/source started (its commit, ACR run, log link and what the
 * commit declares) or that build/wait saw end (the image): the panel follows the build from these.
 */
export default async function execute(input: Input, ctx: any) {
  const d = await recordable(ctx, input.deploy_id, "building");
  if (!d || input.skip) return { recorded: false };
  const at = new Date().toISOString();
  const update =
    input.stage === "started"
      ? {
          sql: `UPDATE cloud_deploys SET sha = $1, message = COALESCE(message, $2), acr_run_id = $3, log_link = $4, detection_json = $5
                WHERE id = $6 AND status = 'building'`,
          params: [input.sha, input.message || null, input.acr_run_id, input.log_link || null, JSON.stringify(input.detection ?? null), d.id],
        }
      : {
          sql: "UPDATE cloud_deploys SET image = $1, image_digest = $2, phases_json = $3 WHERE id = $4 AND status = 'building'",
          params: [input.image, input.digest || null, JSON.stringify(setPhase(setPhase(d.phases, "build", "done", at), "start", "running", at)), d.id],
        };
  await ctx.sql([update]);
  return { recorded: true };
}
