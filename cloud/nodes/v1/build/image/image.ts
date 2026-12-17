import { lstat, mkdtemp, readdir, realpath, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { getRun, packContext, runLogLink, scheduleDockerBuild, uploadSource } from "../../../../lib/azure/acr.ts";
import { detectProject, localReader } from "../../../../lib/detect.ts";
import { downloadTarball, getRef, setStatus } from "../../../../lib/github/repos.ts";
import { activeDeploy, githubToken, savePhases, useAzure } from "../../../../lib/wiring/context.ts";
import { fail, setPhase } from "../../../../lib/wiring/deploy.ts";

type Input = { deploy_id: string; base_image?: string; blokctl?: string; public_url?: string };

const BASE_IMAGE = "crblokcloudcus.azurecr.io/blokctl:3.0.0-beta.6-60d58d1";
const POLL_MS = 5000;

async function run(cmd: string[], cwd: string, stdin?: Uint8Array): Promise<void> {
  const proc = Bun.spawn(cmd, { cwd, stdin: stdin ? new Blob([stdin]) : "ignore", stdout: "pipe", stderr: "pipe" });
  const [out, err, code] = await Promise.all([new Response(proc.stdout).text(), new Response(proc.stderr).text(), proc.exited]);
  if (code !== 0) fail("build_failed", `${cmd.slice(0, 3).join(" ")} failed (${code}): ${(err || out).trim().slice(-500)}`);
}

/** The extensions the migrations create, so the database step can allow them on Azure. */
async function migrationExtensions(dir: string): Promise<string[]> {
  const names = await readdir(join(dir, "migrations")).catch(() => [] as string[]);
  const found = new Set<string>();
  for (const name of names.filter((n) => n.endsWith(".sql"))) {
    const text = await Bun.file(join(dir, "migrations", name)).text();
    for (const m of text.matchAll(/create\s+extension\s+(?:if\s+not\s+exists\s+)?"?([a-z0-9_-]+)"?/gi)) found.add(m[1]!.toLowerCase());
  }
  return [...found].sort();
}

/** Downloads the commit, writes a Dockerfile when it has none, and sends the context to ACR. */
async function startBuild(d: any, sha: string, token: string, input: Input) {
  const dir = await mkdtemp(join(tmpdir(), "blokcloud-build-"));
  try {
    await run(["tar", "-xzf", "-", "-C", dir, "--strip-components=1"], dir, await downloadTarball(d.project.repo, sha, token));
    const root = d.settings.root_dir || ".";
    const top = await realpath(dir);
    const context = await realpath(join(dir, root)).catch(() => "");
    // A root that is a symlink could point the build (and `deploy init`) outside the checkout.
    if (context !== top && !context.startsWith(`${top}/`)) fail("not_a_blok_project", `${root} is not a folder of ${d.project.repo}.`);
    const blokJson = await lstat(join(context, "blok.json")).catch(() => null);
    if (!blokJson?.isFile()) fail("not_a_blok_project", `${root} has no blok.json at ${sha.slice(0, 7)}.`);
    const found = await detectProject(localReader(context), ".");
    const detection = { ...found, root_dir: root, blok_json_paths: undefined, extensions: await migrationExtensions(context) };
    const base = input.base_image || BASE_IMAGE;
    if (!found.has_dockerfile) await run([input.blokctl || "blokctl", "deploy", "init", "--target", "cloudrun", "--base-image", base], context);
    const relativePath = await uploadSource(await packContext(context));
    const runId = await scheduleDockerBuild({ relativePath, image: `apps/${d.project.slug}:d${d.n}`, buildArgs: { BLOKCTL_IMAGE: base } });
    return { runId, detection };
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}

async function rollbackImage(ctx: any, d: any) {
  const { rows } = await ctx.sql("SELECT image, image_digest, detection_json FROM cloud_deploys WHERE id = $1", [d.rollback_of]);
  const t = rows[0];
  if (!t?.image) fail("rollback_target_missing", "The deploy to roll back to has no image any more.");
  await savePhases(ctx, d.id, setPhase(d.phases, "build", "skipped"), { image: t.image, image_digest: t.image_digest, detection_json: t.detection_json });
  return { skip: false, image: t.image };
}

export default async function execute(input: Input, ctx: any) {
  const d = await activeDeploy(ctx, input.deploy_id);
  if (!d) return { skip: true, image: "" };
  useAzure(ctx);
  if (d.kind === "rollback") return rollbackImage(ctx, d);

  const gh = await githubToken(ctx, d.project.repo, d.project.installation_id);
  let sha = d.sha;
  if (!sha) {
    const head = await getRef(d.project.repo, d.settings.branch, gh.token);
    sha = head.sha;
    await ctx.sql("UPDATE cloud_deploys SET sha = $1, message = $2 WHERE id = $3", [sha, head.message.split("\n")[0]!.slice(0, 500), d.id]);
  }
  // Commit statuses are writes: only the App may send them, never the fallback token.
  if (gh.app && input.public_url) {
    await setStatus(d.project.repo, sha, "pending", `Deploy #${d.n} building`, `${input.public_url}/projects/${d.project.id}`, gh.token).catch(() => {});
  }

  // A retried step finds the build it already scheduled instead of starting another.
  let runId = ctx.stepStarts > 1 ? d.acr_run_id : null;
  if (!runId) {
    const started = await startBuild(d, sha, gh.token, input);
    runId = started.runId;
    await ctx.sql("UPDATE cloud_deploys SET acr_run_id = $1, log_link = $2, detection_json = $3 WHERE id = $4", [
      runId,
      await runLogLink(runId),
      JSON.stringify(started.detection),
      d.id,
    ]);
  }
  let build = await getRun(runId);
  while (!build.done) {
    await Bun.sleep(POLL_MS);
    build = await getRun(runId);
  }
  if (build.status !== "Succeeded" || !build.image) {
    fail("build_failed", `The image build ended ${build.status}${build.error ? `: ${build.error}` : ""}; see the build log.`);
  }
  const fresh = await activeDeploy(ctx, d.id);
  await savePhases(ctx, d.id, setPhase(fresh?.phases ?? d.phases, "build", "done"), { image: build.image, image_digest: build.digest ?? null });
  return { skip: false, image: build.image };
}
