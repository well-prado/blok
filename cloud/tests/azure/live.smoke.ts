// Live smoke of the Azure provider, with the operator's `az login`:
//   BLOKCLOUD_LIVE=1 BLOKCTL=/path/to/blokctl bun cloud/tests/azure/live.smoke.ts
// It builds a `blokctl init` app in ACR Tasks, runs it on the Express environment, waits for
// /ready, reads its logs, and deletes by name everything it made (all named `*bcsmoke*`).

import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  deletePullToken,
  deleteRepository,
  ensurePullToken,
  getRun,
  packContext,
  readLog,
  runLogLink,
  scheduleDockerBuild,
  uploadSource,
} from "../../lib/azure/acr.ts";
import { configureAzure } from "../../lib/azure/arm.ts";
import { buildAppBody, deleteApp, putApp, waitReady, waitSucceeded } from "../../lib/azure/containerapp.ts";
import { readAppLogs } from "../../lib/azure/logs.ts";

if (process.env.BLOKCLOUD_LIVE !== "1") {
  console.log("skipped: set BLOKCLOUD_LIVE=1 to run against Azure");
  process.exit(0);
}

const BLOKCTL = process.env.BLOKCTL ?? "blokctl";
const BASE_IMAGE = "crblokcloudcus.azurecr.io/blokctl:3.0.0-beta.6-d3151f3";
const hex = (bytes: number) => Buffer.from(crypto.getRandomValues(new Uint8Array(bytes))).toString("hex");
const slug = `bcsmoke-${hex(3)}`;
const app = `ca-${slug}`;
const timings: [string, number][] = [];

async function step<T>(name: string, fn: () => Promise<T>): Promise<T> {
  const started = performance.now();
  const out = await fn();
  const secs = (performance.now() - started) / 1000;
  timings.push([name, secs]);
  console.log(`  ${name}: ${secs.toFixed(1)} s`);
  return out;
}

function run(cmd: string[], cwd: string): void {
  const res = Bun.spawnSync(cmd, { cwd, stdout: "pipe", stderr: "pipe" });
  if (res.exitCode !== 0) throw new Error(`${cmd.slice(0, 3).join(" ")} failed: ${res.stderr.toString().slice(-500)}`);
}

configureAzure({ mode: "cli" });
console.log(`smoke ${slug}: app ${app}, image apps/${slug}:d1`);
let failed = false;
try {
  const dir = await step("blokctl init + deploy init", async () => {
    const tmp = await mkdtemp(join(tmpdir(), "bcsmoke-"));
    run([BLOKCTL, "init", slug], tmp);
    const dir = join(tmp, slug);
    run([BLOKCTL, "deploy", "init", "--target", "cloudrun", "--base-image", BASE_IMAGE], dir);
    return dir;
  });
  const bytes = await step("pack", () => packContext(dir));
  console.log(`  context: ${(bytes.length / 1024).toFixed(1)} KiB`);
  const relativePath = await step("upload", () => uploadSource(bytes));
  const runId = await step("schedule build", () =>
    scheduleDockerBuild({ relativePath, image: `apps/${slug}:d1`, buildArgs: { BLOKCTL_IMAGE: BASE_IMAGE } }),
  );
  console.log(`  ACR run ${runId}`);
  const build = await step("build (ACR Tasks)", async () => {
    const link = await runLogLink(runId);
    let at = 0;
    let log = "";
    for (;;) {
      const status = await getRun(runId);
      const chunk = await readLog(link, at);
      at = chunk.nextByte;
      log += chunk.text;
      if (status.done) return { status, log };
      await Bun.sleep(5000);
    }
  });
  const logLines = build.log.split("\n").filter(Boolean);
  console.log(`  build log: ${logLines.length} lines read incrementally; last 3:`);
  for (const line of logLines.slice(-3)) console.log(`    | ${line}`);
  const { status } = build;
  console.log(`  run ${status.status}: queued ${secsBetween(status.createdAt, status.startedAt)} s, built ${secsBetween(status.startedAt, status.finishedAt)} s`);
  if (status.status !== "Succeeded" || !status.image) throw new Error(`build ${status.status}: ${status.error ?? ""}`);
  console.log(`  image ${status.image}`);

  const pull = await step("pull token", () => ensurePullToken(slug));
  const body = buildAppBody({
    name: app,
    tier: "hibernate",
    deployN: 1,
    image: status.image,
    registryUsername: pull.username,
    registryPassword: pull.password,
    databaseUrl: "sqlite:///tmp/blok.sqlite?mode=rwc", // no Postgres for a smoke
    jwtSecret: hex(32),
    connections: { smoke: { marker: "smoke" } },
    variables: [
      { name: "BLOK_PUBLIC_SMOKE", value: slug },
      { name: "SMOKE_SECRET", value: hex(8), secret: true },
    ],
  });
  await step("PUT container app", () => putApp(app, body));
  const ca = await step("provisioned (Succeeded)", () => waitSucceeded(app));
  const url = `https://${ca.properties.configuration.ingress.fqdn}`;
  console.log(`  url ${url}, revision ${ca.properties.latestRevisionName}`);
  const readyMs = await step("/ready", () => waitReady(url));
  if (readyMs === null) throw new Error("/ready did not answer within 2 min");
  const lines = await step("runtime logs", () => readAppLogs(app, { tailLines: 30 }));
  console.log(`  ${lines.length} log lines; last 5:`);
  for (const l of lines.slice(-5)) console.log(`    | ${l.at} ${l.stream} ${l.text}`);
} catch (e) {
  failed = true;
  console.error(`FAILED: ${(e as Error).message}`);
} finally {
  console.log("cleanup (by name):");
  for (const [what, fn] of [
    [`container app ${app}`, () => deleteApp(app)],
    [`repository apps/${slug}`, () => deleteRepository(slug)],
    [`token and scope map ${slug}-pull`, () => deletePullToken(slug)],
  ] as const) {
    await step(`delete ${what}`, fn).catch((e) => {
      failed = true;
      console.error(`  could not delete ${what}: ${(e as Error).message}`);
    });
  }
  const total = timings.reduce((sum, [, s]) => sum + s, 0);
  console.log(`total ${total.toFixed(1)} s; ${failed ? "FAILED" : "OK"}`);
  process.exit(failed ? 1 : 0);
}

function secsBetween(a?: string, b?: string): string {
  return a && b ? ((Date.parse(b) - Date.parse(a)) / 1000).toFixed(1) : "?";
}
