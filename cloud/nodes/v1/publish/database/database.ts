import { AZURE, armRequest, groupPath } from "../../../../lib/azure/arm.ts";
import { seal, unseal } from "../../../../lib/seal.ts";
import {
  type PgServer,
  activeDeploy,
  hex,
  ident,
  pgServer,
  pgUrl,
  rootKey,
  savePhases,
  tenantDb,
  useAzure,
  withPg,
} from "../../../../lib/wiring/context.ts";
import { fail, setPhase } from "../../../../lib/wiring/deploy.ts";

/** Lets the server create the extensions the app's migrations ask for (`azure.extensions`). */
async function allowExtensions(server: PgServer, wanted: string[]): Promise<void> {
  if (!wanted.length) return;
  const path = `${groupPath(AZURE.coreGroup)}/providers/Microsoft.DBforPostgreSQL/flexibleServers/${server.host.split(".")[0]}/configurations/azure.extensions?api-version=2024-08-01`;
  const param = (await armRequest("GET", path)).properties;
  const split = (v: string | undefined) => String(v ?? "").split(",").map((s) => s.trim()).filter(Boolean);
  const allowed = new Map(split(param.allowedValues).map((v) => [v.toLowerCase(), v]));
  const have = split(param.value);
  const missing = wanted.filter((e) => !have.some((h) => h.toLowerCase() === e));
  for (const e of missing) if (!allowed.has(e)) fail("extension_unavailable", `Azure Postgres does not offer the extension ${e}.`);
  if (missing.length) {
    await armRequest("PUT", path, { properties: { value: [...have, ...missing.map((e) => allowed.get(e))].join(","), source: "user-override" } });
  }
}

/** The project's database row, made (with a new password, sealed) before anything uses it. */
async function databaseRow(ctx: any, projectId: string, server: PgServer, db: string) {
  const read = async () => (await ctx.sql("SELECT server, db_name, role, password_sealed FROM cloud_databases WHERE project_id = $1", [projectId])).rows[0];
  let row = await read();
  if (!row) {
    await ctx.sql(
      "INSERT INTO cloud_databases (project_id, server, db_name, role, password_sealed) VALUES ($1, $2, $3, $3, $4) ON CONFLICT (project_id) DO NOTHING",
      [projectId, server.host, db, await seal(await rootKey(ctx), hex(16))],
    );
    row = await read();
  }
  return row;
}

export default async function execute(input: { deploy_id: string }, ctx: any) {
  const d = await activeDeploy(ctx, input.deploy_id);
  if (!d) return { skip: true, database: "", server: "" };
  await savePhases(ctx, d.id, setPhase(d.phases, "start", "running"));
  const server = pgServer(ctx, d.settings.plan);
  const row = await databaseRow(ctx, d.project.id, server, tenantDb(d.project.slug));
  if (row.server !== server.host) {
    fail("plan_change_unsupported", `The database lives on ${row.server}; moving a deployed project to another plan is not supported yet.`);
  }
  const extensions: string[] = d.detection?.extensions ?? [];
  if (extensions.length) {
    useAzure(ctx);
    await allowExtensions(server, extensions);
  }
  const password = await unseal(await rootKey(ctx), row.password_sealed);
  if (!/^[0-9a-f]+$/.test(password)) fail("database_failed", "The stored database password is not one the control plane made.");
  const role = ident(row.role);
  const db = ident(row.db_name);
  await withPg(pgUrl(server.host, server.user, server.password, "postgres"), async (sql) => {
    const exists = (await sql`SELECT 1 FROM pg_roles WHERE rolname = ${row.role}`).length > 0;
    await sql.unsafe(`${exists ? "ALTER" : "CREATE"} ROLE ${role} WITH LOGIN PASSWORD '${password}'`);
    if ((await sql`SELECT 1 FROM pg_database WHERE datname = ${row.db_name}`).length === 0) {
      // The admin must be able to SET ROLE to the owner it names (Postgres 16+).
      await sql.unsafe(`GRANT ${role} TO CURRENT_USER`);
      await sql.unsafe(`CREATE DATABASE ${db} OWNER ${role}`);
    }
  });
  // On Azure `public` belongs to azure_pg_admin: without the grant the first migration fails.
  await withPg(pgUrl(server.host, server.user, server.password, row.db_name), async (sql) => {
    await sql.unsafe(`GRANT CREATE ON SCHEMA public TO ${role}`);
    for (const e of extensions) await sql.unsafe(`CREATE EXTENSION IF NOT EXISTS "${e.replace(/[^a-z0-9_-]/g, "")}"`);
  });
  return { skip: false, database: row.db_name, server: server.name };
}
