const SELECT = `
SELECT d.id, d.project_id, d.n, d.kind, d.sha, d.message, d.branch, d.status, d.failed_step, d.phases_json,
       d.image, d.image_digest, d.revision, d.settings_json, d.acr_run_id, d.log_link, d.created_at,
       d.finished_at, d.run_id, p.name AS project_name, p.url
FROM cloud_deploys d JOIN cloud_projects p ON p.id = d.project_id`;

function view(r: any) {
  const { phases_json, settings_json, ...rest } = r;
  return { ...rest, phases: JSON.parse(phases_json), settings: JSON.parse(settings_json) };
}

function notFound(what: string): never {
  throw Object.assign(new Error(`No such ${what}.`), { code: "not_found" });
}

export default async function execute(input: { deploy_id?: string; project_id?: string }, ctx: any) {
  if (input.deploy_id !== undefined) {
    const { rows } = await ctx.sql(`${SELECT} WHERE d.id = $1`, [input.deploy_id]);
    if (!rows[0]) notFound("deploy");
    return { deploy: view(rows[0]) };
  }
  const [project, deploys] = await ctx.sql([
    { sql: "SELECT id FROM cloud_projects WHERE id = $1", params: [input.project_id ?? ""] },
    { sql: `${SELECT} WHERE d.project_id = $1 ORDER BY d.n DESC LIMIT 100`, params: [input.project_id ?? ""] },
  ]);
  if (!project.rows[0]) notFound("project");
  return { deploys: deploys.rows.map(view) };
}
