// Puts the BLOK Cloud control plane on Azure: `ca-blokcloud-control`, Always-on in the standard
// environment, acting through the identity `id-blokcloud-control` (Contributor on the blokcloud-*
// groups) instead of anyone's `az login`.
//   bun scripts/host.ts            (from cloud/; run again to ship a new commit)
// It builds this checkout's committed cloud/ (HEAD) in ACR and uses the same database and secrets as
// local.ts (run that once first), so projects carry over. Stop local.ts once this one answers:
// two control planes on one database would both run the clock.
import { mkdtempSync, readFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { AZURE, configureAzure } from "../lib/azure/arm.ts";
import { getRun, packContext, runLogLink, scheduleDockerBuild, uploadSource } from "../lib/azure/acr.ts";
import { buildAppBody, putApp, waitReady, waitSucceeded } from "../lib/azure/containerapp.ts";
import { pgUrl } from "../lib/wiring/context.ts";
import { BASE_IMAGE } from "../nodes/v1/build/source/source.ts";

const NAME = "ca-blokcloud-control";
const DB = "blokcloud_control";
const HOME = join(homedir(), ".blokcloud");
const repo = join(import.meta.dir, "../..");

function run(cmd: string[], cwd = repo): string {
  const r = Bun.spawnSync(cmd, { cwd, stderr: "pipe" });
  if (r.exitCode !== 0) throw new Error(`${cmd.slice(0, 3).join(" ")} failed: ${r.stderr.toString().trim()}`);
  return r.stdout.toString().trim();
}
const kept = (name: string) => readFileSync(join(HOME, "control-plane", name), "utf8").trim();
const az = (args: string[]) => run(["az", ...args, "-o", "tsv"]);

const sha = run(["git", "rev-parse", "--short=7", "HEAD"]);
if (run(["git", "status", "--porcelain", "--", "cloud"])) console.warn(`note: cloud/ has uncommitted changes; this ships ${sha} as committed.`);
const identityId = az(["identity", "show", "-g", AZURE.coreGroup, "-n", "id-blokcloud-control", "--query", "id"]);
const clientId = az(["identity", "show", "-g", AZURE.coreGroup, "-n", "id-blokcloud-control", "--query", "clientId"]);
const envDomain = az(["containerapp", "env", "show", "-g", AZURE.appsGroup, "-n", AZURE.environments.always_on, "--query", "properties.defaultDomain"]);
const url = `https://${NAME}.${envDomain}`;
const azure = JSON.parse(readFileSync(join(HOME, "azure-centralus.secret.json"), "utf8"));
const conn = (s: any) => ({ host: s.host, admin_user: s.admin_user, admin_password: s.admin_password });

// 1. The image: committed cloud/ without the panel's source and the tests, built like a tenant app.
const dir = mkdtempSync(join(tmpdir(), "blokcloud-host-"));
run(["sh", "-c", `git archive --format=tar HEAD -- cloud ':(exclude)cloud/panel' ':(exclude)cloud/tests' | tar -x -C "$1"`, "sh", dir]);
const context = join(dir, "cloud");
run([process.env.BLOKCTL ?? join(repo, "target/release/blokctl"), "deploy", "init", "--target", "cloudrun", "--base-image", BASE_IMAGE], context);
configureAzure({ mode: "cli" });
const runId = await scheduleDockerBuild({
  relativePath: await uploadSource(await packContext(context)),
  image: `apps/blokcloud-control:${sha}`,
  buildArgs: { BLOKCTL_IMAGE: BASE_IMAGE },
});
console.log(`build ${runId} (${sha}) started`);
let build = await getRun(runId);
while (!build.done) {
  await Bun.sleep(5000);
  build = await getRun(runId);
}
if (build.status !== "Succeeded" || !build.image) {
  console.error(`build ${build.status}: ${build.error ?? ""}\nlog: ${await runLogLink(runId)}`);
  process.exit(1);
}
console.log(`built ${build.image}`);

// 2. The app: a tenant app's body, then pulled and run by the identity, one replica, one revision.
const body = buildAppBody({
  name: NAME,
  tier: "always_on",
  deployN: 0,
  image: build.image,
  registryUsername: "",
  registryPassword: "",
  databaseUrl: pgUrl(azure.postgres_private.host, DB, kept("db.password"), DB),
  jwtSecret: kept("jwt.secret"),
  connections: {
    "root-key": { key: kept("root.key") },
    azure: { mode: "identity", client_id: clientId, subscription: AZURE.subscription },
    "pg-public": conn(azure.postgres),
    "pg-private": conn(azure.postgres_private),
  },
  variables: [{ name: "BLOK_PUBLIC_URL", value: url }],
});
body.tags = { project: "blok-cloud", "blok-app": "blokcloud-control", role: "control-plane" };
body.identity = { type: "UserAssigned", userAssignedIdentities: { [identityId]: {} } };
const config = body.properties.configuration;
config.activeRevisionsMode = "Single";
config.registries = [{ server: AZURE.acrServer, identity: identityId }];
config.secrets = config.secrets.filter((s: { name: string }) => s.name !== "acr-pull");
delete body.properties.template.revisionSuffix;
// One replica: two would both run the clock and the queue workers.
body.properties.template.scale = { minReplicas: 1, maxReplicas: 1 };
const env = body.properties.template.containers[0].env;
env.find((e: { name: string }) => e.name === "BLOK_DB_POOL_MAX").value = "10";

await putApp(NAME, body);
await waitSucceeded(NAME);
const ms = await waitReady(url, 300_000);
if (ms === null) {
  console.error(`${url} did not answer /ready in 5 minutes: az containerapp logs show -g ${AZURE.appsGroup} -n ${NAME}`);
  process.exit(1);
}
console.log(`BLOK Cloud: ${url}  (${sha}, ready in ${Math.round(ms / 1000)} s)`);
