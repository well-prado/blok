import { clock } from "../../../../lib/azure/arm.ts";
import { deactivateRevision, getApp, listRevisions, setTraffic, waitReady, waitSucceeded } from "../../../../lib/azure/containerapp.ts";
import { setStatus } from "../../../../lib/github/repos.ts";
import { activeDeploy, appName, githubToken, useAzure } from "../../../../lib/wiring/context.ts";
import { fail, setPhase } from "../../../../lib/wiring/deploy.ts";

const READY_MS = 600_000;

/** Always-on: the new revision answers /ready on its own address, then takes all the traffic. */
async function standard(app: string, revision: string): Promise<string[]> {
  const rev = (await listRevisions(app)).find((r) => r.name === revision);
  if (!rev) fail("not_ready", `The revision ${revision} does not exist.`);
  if ((await waitReady(`https://${rev.properties.fqdn}`, READY_MS)) === null) {
    fail("not_ready", `The revision ${revision} did not answer /ready within 10 minutes; see the runtime logs.`);
  }
  await setTraffic(app, revision);
  const warnings: string[] = [];
  for (const r of await listRevisions(app)) {
    if (r.name === revision || !r.properties.active) continue;
    await deactivateRevision(app, r.name).catch((e) => warnings.push(`could not deactivate ${r.name}: ${e.message}`));
  }
  return warnings;
}

/** Hibernate (Single mode): /ready wakes the app; the new revision must be the latest ready one. */
async function express(app: string, url: string): Promise<string> {
  if ((await waitReady(url, READY_MS)) === null) fail("not_ready", `${url}/ready did not answer within 10 minutes; see the runtime logs.`);
  const started = clock.now();
  for (;;) {
    const ca = await getApp(app);
    const { latestRevisionName: latest, latestReadyRevisionName: ready } = ca?.properties ?? {};
    if (latest && latest === ready) return latest;
    if (clock.now() - started > READY_MS) fail("not_ready", `The revision ${latest} did not become ready; see the runtime logs.`);
    await waitReady(url, 30_000);
    await clock.sleep(3000);
  }
}

export default async function execute(input: { deploy_id: string; public_url?: string }, ctx: any) {
  const d = await activeDeploy(ctx, input.deploy_id);
  if (!d) return { skip: true, url: "", revision: "", warnings: [] };
  useAzure(ctx);
  const app = appName(d.project.slug);
  const ca = await waitSucceeded(app);
  const url = `https://${ca.properties.configuration.ingress.fqdn}`;
  let revision = d.revision ?? "";
  let warnings: string[] = [];
  if (d.settings.plan === "always_on") warnings = await standard(app, revision);
  else revision = await express(app, url);

  const at = new Date().toISOString();
  const phases = setPhase(setPhase(d.phases, "start", "done", at), "live", "done", at);
  await ctx.sql([
    {
      sql: "UPDATE cloud_deploys SET status = 'live', phases_json = $1, revision = $2, finished_at = $3 WHERE id = $4 AND status = 'starting'",
      params: [JSON.stringify(phases), revision, at, d.id],
      expect: { rows: 1 }, // else nothing below happens
    },
    {
      sql: "UPDATE cloud_deploys SET status = 'superseded' WHERE project_id = $1 AND status = 'live' AND id <> $2",
      params: [d.project.id, d.id],
    },
    {
      sql: "UPDATE cloud_projects SET status = 'running', url = $1, current_deploy_id = $2 WHERE id = $3",
      params: [url, d.id, d.project.id],
    },
  ]).catch((e: any) => {
    if (e?.code === "sql_expect_failed") fail("not_ready", "The deploy changed state while it started.");
    throw e;
  });
  const sha = (await ctx.sql("SELECT sha FROM cloud_deploys WHERE id = $1", [d.id])).rows[0]?.sha;
  if (sha && input.public_url) {
    const gh = await githubToken(ctx, d.project.repo, d.project.installation_id).catch(() => null);
    if (gh?.app) await setStatus(d.project.repo, sha, "success", `Deploy #${d.n} is live`, url, gh.token).catch(() => {});
  }
  return { skip: false, url, revision, warnings };
}
