const SELECT = `
SELECT p.id, p.name, p.slug, p.repo, p.installation_id, p.branch, p.root_dir, p.tier, p.region, p.url,
       p.status, p.current_deploy_id, p.pending_json, p.created_at,
       d.id AS d_id, d.n AS d_n, d.kind AS d_kind, d.status AS d_status, d.sha AS d_sha,
       d.message AS d_message, d.created_at AS d_created_at, d.finished_at AS d_finished_at,
       (SELECT MIN(w.at) FROM cloud_wakes w WHERE w.project_id = p.id AND w.woke_at IS NULL) AS next_wake_at,
       db.db_name, c.detection_json AS c_detection
FROM cloud_projects p
LEFT JOIN cloud_databases db ON db.project_id = p.id
LEFT JOIN cloud_deploys c ON c.id = p.current_deploy_id
LEFT JOIN cloud_deploys d ON d.project_id = p.id
  AND d.n = (SELECT MAX(x.n) FROM cloud_deploys x WHERE x.project_id = p.id)`;

function view(r: any) {
  const migrations = r.c_detection ? Number(JSON.parse(r.c_detection).migrations ?? 0) : 0;
  return {
    id: r.id,
    name: r.name,
    slug: r.slug,
    repo: r.repo,
    installation_id: r.installation_id,
    branch: r.branch,
    root_dir: r.root_dir,
    plan: r.tier,
    region: r.region,
    url: r.url,
    status: r.status,
    current_deploy_id: r.current_deploy_id,
    pending: r.pending_json !== null,
    next_wake_at: r.next_wake_at,
    created_at: r.created_at,
    database: r.db_name ? { name: r.db_name, migrations, last_migration: null } : null,
    last_deploy: r.d_id
      ? {
          id: r.d_id,
          n: r.d_n,
          kind: r.d_kind,
          status: r.d_status,
          sha: r.d_sha,
          message: r.d_message,
          created_at: r.d_created_at,
          finished_at: r.d_finished_at,
        }
      : null,
  };
}

export default async function execute(input: { project_id?: string }, ctx: any) {
  if (input.project_id === undefined) {
    const { rows } = await ctx.sql(`${SELECT} ORDER BY p.created_at DESC, p.id`, []);
    return { projects: rows.map(view) };
  }
  const { rows } = await ctx.sql(`${SELECT} WHERE p.id = $1`, [input.project_id]);
  if (!rows[0]) throw Object.assign(new Error("No such project."), { code: "not_found" });
  return { project: view(rows[0]) };
}
