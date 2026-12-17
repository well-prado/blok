type Input = {
  actor: string;
  name: string;
  repo: string;
  branch: string;
  root_dir?: string;
  plan: string;
  region?: string;
  installation_id?: number;
};

const PLANS = ["hibernate", "always_on"];
const REGIONS = ["centralus"];

function fail(code: string, message: string): never {
  throw Object.assign(new Error(message), { code });
}

export default async function execute(input: Input, ctx: any) {
  const name = String(input.name ?? "").trim();
  const slug = name.toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");
  const rootDir = String(input.root_dir ?? "").replace(/^\.\//, "");
  const region = input.region ?? "centralus";
  // The container app is `ca-<slug>`: at most 32 characters, a letter first, no trailing `-`.
  if (!name || name.length > 63 || !/^[a-z](?:[a-z0-9-]{0,27}[a-z0-9])?$/.test(slug)) {
    fail("invalid_input", "The name must start with a letter and give a slug of 1 to 29 letters, digits and dashes.");
  }
  // The control plane itself runs as `ca-blokcloud-control` (scripts/host.ts): a project there would replace it.
  if (slug === "blokcloud-control") fail("slug_taken", `The slug "${slug}" is reserved for BLOK Cloud itself.`);
  if (!/^[A-Za-z0-9-]+\/[A-Za-z0-9._-]+$/.test(input.repo)) fail("invalid_input", "repo must be owner/name.");
  if (!/^[A-Za-z0-9._\/-]{1,255}$/.test(input.branch) || input.branch.includes("..")) fail("invalid_input", "Invalid branch name.");
  if (!/^[A-Za-z0-9._\/-]*$/.test(rootDir) || rootDir.startsWith("/") || rootDir.split("/").includes("..")) {
    fail("invalid_input", "root_dir must be a path inside the repository.");
  }
  if (!PLANS.includes(input.plan)) fail("invalid_input", `plan must be one of ${PLANS.join(", ")}.`);
  if (!REGIONS.includes(region)) fail("invalid_input", `region must be one of ${REGIONS.join(", ")}.`);

  const id = `prj_${crypto.randomUUID().replaceAll("-", "").slice(0, 16)}`;
  const at = new Date().toISOString();
  try {
    await ctx.sql([
      {
        sql: "INSERT INTO cloud_projects (id, name, slug, repo, installation_id, branch, root_dir, tier, region, url, status, current_deploy_id, pending_json, created_at) VALUES ($1, $2, $3, $4, CAST($5 AS BIGINT), $6, $7, $8, $9, NULL, 'deploying', NULL, NULL, $10) ON CONFLICT (slug) DO NOTHING",
        params: [id, name, slug, input.repo, input.installation_id ?? null, input.branch, rootDir, input.plan, region, at],
        expect: { rows: 1 },
      },
      {
        sql: "INSERT INTO cloud_audit (id, at, actor, action, object, data_json) VALUES ($1, $2, $3, $4, $5, $6)",
        params: [`aud_${crypto.randomUUID().replaceAll("-", "")}`, at, input.actor, "project.create", id, JSON.stringify({ name, slug, repo: input.repo, plan: input.plan })],
      },
    ]);
  } catch (err: any) {
    if (err?.code === "sql_expect_failed") fail("slug_taken", `Another project already uses the slug "${slug}".`);
    throw err;
  }
  return { project_id: id, slug };
}
