import { ensurePullToken } from "../../../../lib/azure/acr.ts";
import { activateRevision, buildAppBody, listRevisions, putApp } from "../../../../lib/azure/containerapp.ts";
import { seal, unseal } from "../../../../lib/seal.ts";
import { type Deploy, activeDeploy, appName, hex, pgUrl, rootKey, useAzure } from "../../../../lib/wiring/context.ts";
import { fail, releaseValues, secretPart } from "../../../../lib/wiring/deploy.ts";

type Active = Deploy & { project: NonNullable<Deploy["project"]> };

/** The project's own JWT secret: made once, sealed, kept for every deploy after. */
async function projectJwt(ctx: any, projectId: string, key: CryptoKey): Promise<string> {
  const read = async () => (await ctx.sql("SELECT jwt_sealed FROM cloud_projects WHERE id = $1", [projectId])).rows[0]?.jwt_sealed;
  let sealed = await read();
  if (!sealed) {
    await ctx.sql("UPDATE cloud_projects SET jwt_sealed = $1 WHERE id = $2 AND jwt_sealed IS NULL", [await seal(key, hex(32)), projectId]);
    sealed = await read();
  }
  return unseal(key, sealed);
}

/** The sealed rows of exactly the versions the deploy's settings name. */
async function sealedValues(ctx: any, d: Active) {
  const [env, conns] = await ctx.sql([
    { sql: "SELECT key, version, value_sealed FROM cloud_env WHERE project_id = $1", params: [d.project.id] },
    { sql: "SELECT name, version, fields_sealed FROM cloud_connections WHERE project_id = $1", params: [d.project.id] },
  ]);
  return {
    env: new Map<string, string>(env.rows.map((r: any) => [`${r.key}:${Number(r.version)}`, r.value_sealed])),
    connections: new Map<string, string>(conns.rows.map((r: any) => [`${r.name}:${Number(r.version)}`, r.fields_sealed])),
  };
}

/**
 * A rollback on Always-on brings the old revision back when it still exists and its app-level
 * secrets would be the same; otherwise (and on Hibernate) the old image is put again with the
 * old deploy's values.
 */
async function reactivate(ctx: any, d: Active, app: string): Promise<string | null> {
  if (d.kind !== "rollback" || d.settings.plan !== "always_on") return null;
  const [target, live] = await ctx.sql([
    { sql: "SELECT revision, settings_json FROM cloud_deploys WHERE id = $1", params: [d.rollback_of] },
    { sql: "SELECT settings_json FROM cloud_deploys WHERE id = $1", params: [d.project.current_deploy_id ?? ""] },
  ]);
  const t = target.rows[0];
  if (!t?.revision || !live.rows[0] || secretPart(JSON.parse(t.settings_json)) !== secretPart(JSON.parse(live.rows[0].settings_json))) return null;
  if (!(await listRevisions(app)).some((r) => r.name === t.revision)) return null;
  await activateRevision(app, t.revision);
  return t.revision;
}

export default async function execute(input: { deploy_id: string }, ctx: any) {
  const d = await activeDeploy(ctx, input.deploy_id);
  if (!d) return { skip: true, revision: "", mode: "none" };
  if (!d.image) fail("release_failed", "The deploy has no image.");
  useAzure(ctx);
  const app = appName(d.project.slug);

  const back = await reactivate(ctx, d, app);
  if (back) {
    await ctx.sql("UPDATE cloud_deploys SET status = 'starting', revision = $1 WHERE id = $2", [back, d.id]);
    return { skip: false, revision: back, mode: "activate" };
  }

  const key = await rootKey(ctx);
  const values = await releaseValues(d.settings, await sealedValues(ctx, d), (s) => unseal(key, s));
  const { rows } = await ctx.sql(
    `SELECT b.server, b.db_name, b.role, b.password_sealed, l.revision AS live_revision
     FROM cloud_projects p LEFT JOIN cloud_databases b ON b.project_id = p.id LEFT JOIN cloud_deploys l ON l.id = p.current_deploy_id
     WHERE p.id = $1`,
    [d.project.id],
  );
  const db = rows[0];
  const pull = await ensurePullToken(d.project.slug);
  const body = buildAppBody({
    name: app,
    tier: d.settings.plan as "hibernate" | "always_on",
    deployN: d.n,
    image: d.image,
    registryUsername: pull.username,
    registryPassword: pull.password,
    databaseUrl: db?.server ? pgUrl(db.server, db.role, await unseal(key, db.password_sealed), db.db_name) : undefined,
    jwtSecret: values.jwtSecret ?? (await projectJwt(ctx, d.project.id, key)),
    connections: values.connections,
    variables: values.variables,
  });
  // Always-on keeps serving the live revision until the new one answers /ready (the ready step moves the traffic).
  const live = d.settings.plan === "always_on" ? db?.live_revision : null;
  if (live) body.properties.configuration.ingress.traffic = [{ revisionName: live, weight: 100 }];
  await putApp(app, body);
  const revision = d.settings.plan === "always_on" ? `${app}--d${d.n}` : null;
  await ctx.sql("UPDATE cloud_deploys SET status = 'starting', revision = $1 WHERE id = $2", [revision, d.id]);
  return { skip: false, revision: revision ?? "", mode: "put" };
}
