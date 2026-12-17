import { getRun } from "../../../../lib/azure/acr.ts";
import { clock } from "../../../../lib/azure/arm.ts";
import { activeDeploy, useAzure } from "../../../../lib/wiring/context.ts";
import { fail } from "../../../../lib/wiring/deploy.ts";

const POLL_MS = 5000;
const none = { skip: true, image: "", digest: "" };

/** Follows the ACR build until it ends; stops early when the deploy is replaced or gone. */
export default async function execute(input: { deploy_id: string; acr_run_id?: string }, ctx: any) {
  if (!input.acr_run_id || !(await activeDeploy(ctx, input.deploy_id))) return none;
  useAzure(ctx);
  let build = await getRun(input.acr_run_id);
  while (!build.done) {
    await clock.sleep(POLL_MS);
    if (!(await activeDeploy(ctx, input.deploy_id))) return none;
    build = await getRun(input.acr_run_id);
  }
  if (build.status !== "Succeeded" || !build.image) {
    fail("build_failed", `The image build ended ${build.status}${build.error ? `: ${build.error}` : ""}; see the build log.`);
  }
  return { skip: false, image: build.image, digest: build.digest ?? "" };
}
