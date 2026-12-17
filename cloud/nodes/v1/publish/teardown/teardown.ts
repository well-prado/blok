import { deletePullToken, deleteRepository } from "../../../../lib/azure/acr.ts";
import { deleteApp } from "../../../../lib/azure/containerapp.ts";
import { removeDomain } from "../../../../lib/azure/domains.ts";
import { appName, audit, ident, pgServerByHost, pgUrl, useAzure, withPg } from "../../../../lib/wiring/context.ts";
import { fail } from "../../../../lib/wiring/deploy.ts";

type Input = { actor: string; project_id: string; confirm_name?: string };

/**
 * Removes what a project made outside the control plane's database: its custom domains and
 * their certificates, the container app, the pull token, the ACR repository, and the tenant
 * database and role. The rows go after, in core/project-delete.
 */
export default async function execute(input: Input, ctx: any) {
  const [projects, started, databases, domains] = await ctx.sql([
    { sql: "SELECT name, slug FROM cloud_projects WHERE id = $1", params: [input.project_id] },
    { sql: "SELECT COUNT(*) AS n FROM cloud_deploys WHERE project_id = $1 AND status <> 'queued'", params: [input.project_id] },
    { sql: "SELECT server, db_name, role FROM cloud_databases WHERE project_id = $1", params: [input.project_id] },
    { sql: "SELECT host FROM cloud_domains WHERE project_id = $1", params: [input.project_id] },
  ]);
  const p = projects.rows[0];
  if (!p) fail("not_found", "No such project.");
  if (input.confirm_name !== p.name) fail("confirm_mismatch", "confirm_name must equal the project's name.");
  // A project whose deploys never left the queue made nothing outside this database.
  if (Number(started.rows[0].n) === 0 && !databases.rows[0] && !domains.rows[0]) return { project_id: input.project_id, removed: [] };

  useAzure(ctx);
  const app = appName(p.slug);
  const removed: string[] = [];
  for (const { host } of domains.rows) {
    await removeDomain(app, host).catch((e) => {
      if (e?.status !== 404) throw e; // the app is gone already
    });
    removed.push(`domain ${host}`);
  }
  await deleteApp(app);
  removed.push(`container app ${app}`);
  await deletePullToken(p.slug);
  await deleteRepository(p.slug);
  removed.push(`pull token ${p.slug}-pull`, `repository apps/${p.slug}`);

  const db = databases.rows[0];
  if (db) {
    const server = pgServerByHost(ctx, db.server);
    await withPg(pgUrl(server.host, server.user, server.password, "postgres"), async (sql) => {
      await sql.unsafe(`DROP DATABASE IF EXISTS ${ident(db.db_name)} WITH (FORCE)`);
      await sql.unsafe(`DROP ROLE IF EXISTS ${ident(db.role)}`);
    });
    removed.push(`database ${db.db_name} and role ${db.role} on ${db.server}`);
  }
  await ctx.sql([audit(input.actor, "project.teardown", input.project_id, { slug: p.slug, removed })]);
  return { project_id: input.project_id, removed };
}
