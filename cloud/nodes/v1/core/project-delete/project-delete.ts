const CHILDREN = ["cloud_env", "cloud_connections", "cloud_domains", "cloud_databases", "cloud_wakes", "cloud_deploys"];

function fail(code: string, message: string): never {
  throw Object.assign(new Error(message), { code });
}

export default async function execute(input: { actor: string; project_id: string; confirm_name?: string }, ctx: any) {
  const id = input.project_id;
  const { rows } = await ctx.sql("SELECT name, slug FROM cloud_projects WHERE id = $1", [id]);
  if (!rows[0]) fail("not_found", "No such project.");
  if (input.confirm_name !== rows[0].name) fail("confirm_mismatch", "confirm_name must equal the project's name.");
  await ctx.sql([
    ...CHILDREN.map((table) => ({ sql: `DELETE FROM ${table} WHERE project_id = $1`, params: [id] })),
    { sql: "DELETE FROM cloud_projects WHERE id = $1", params: [id], expect: { rows: 1 } },
    {
      sql: "INSERT INTO cloud_audit (id, at, actor, action, object, data_json) VALUES ($1, $2, $3, $4, $5, $6)",
      params: [
        `aud_${crypto.randomUUID().replaceAll("-", "")}`,
        new Date().toISOString(),
        input.actor,
        "project.delete",
        id,
        JSON.stringify({ name: rows[0].name, slug: rows[0].slug }),
      ],
    },
  ]);
  return { project_id: id, deleted: true };
}
