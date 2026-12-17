// What block E's nodes share that needs the node's ctx: the Azure connection, the root key, a
// GitHub token (the App's installation, else the `github-token` fallback), the tenant Postgres
// servers, and a deploy loaded with its project and checked to still be worth running.
import { SQL } from "bun";
import { configureAzure } from "../azure/arm.ts";
import { installationToken, listInstallations } from "../github/app.ts";
import { loadKey, unseal } from "../seal.ts";
import { fail, type Phase, type Settings } from "./deploy.ts";

export type Ctx = { sql: (text: any, params?: unknown[]) => Promise<any>; connections?: Record<string, any>; stepStarts?: number };

export const appName = (slug: string): string => `ca-${slug}`;
export const tenantDb = (slug: string): string => `app_${slug.replaceAll("-", "_")}`;
export const hex = (bytes: number): string => Buffer.from(crypto.getRandomValues(new Uint8Array(bytes))).toString("hex");
export const audit = (actor: string, action: string, object: string, data: unknown) => ({
  sql: "INSERT INTO cloud_audit (id, at, actor, action, object, data_json) VALUES ($1, $2, $3, $4, $5, $6)",
  params: [`aud_${hex(16)}`, new Date().toISOString(), actor, action, object, JSON.stringify(data)],
});

/** Points lib/azure at the `azure` connection ({ mode: "cli" | "identity", client_id?, subscription? }). */
export function useAzure(ctx: Ctx): void {
  const c = ctx.connections?.azure;
  if (c?.mode !== "cli" && c?.mode !== "identity") fail("azure_not_configured", 'The azure connection needs mode "cli" or "identity".');
  const subscription = c.subscription || undefined;
  configureAzure(c.mode === "identity" ? { mode: "identity", client_id: c.client_id || undefined, subscription } : { mode: "cli", subscription });
}

export const rootKey = (ctx: Ctx): Promise<CryptoKey> => loadKey(ctx.connections?.["root-key"]);

// ---- GitHub -------------------------------------------------------------------------------

export interface GitHubApp {
  appId: number;
  slug: string;
  pem: string;
}

export async function githubApp(ctx: Ctx): Promise<GitHubApp | null> {
  const { rows } = await ctx.sql("SELECT app_id, slug, private_key_sealed FROM cloud_github WHERE id = 1");
  if (!rows[0]) return null;
  return { appId: Number(rows[0].app_id), slug: rows[0].slug, pem: await unseal(await rootKey(ctx), rows[0].private_key_sealed) };
}

export interface GitHubAuth {
  token: string;
  /** True for an App installation token, the only kind that may write commit statuses. */
  app: boolean;
  installation_id: number | null;
}

/** A token that reads `repo`: the App installation that reaches its owner, else the fallback token. */
export async function githubToken(ctx: Ctx, repo: string, installationId?: number | null): Promise<GitHubAuth> {
  const app = await githubApp(ctx);
  if (app) {
    let id = installationId ? Number(installationId) : null;
    if (!id) {
      const owner = repo.split("/")[0]?.toLowerCase();
      id = (await listInstallations(app.appId, app.pem)).find((i) => i.account.toLowerCase() === owner)?.id ?? null;
    }
    if (id) return { token: await installationToken(app.appId, app.pem, id), app: true, installation_id: id };
  }
  const token = ctx.connections?.["github-token"]?.token;
  if (!token) fail("github_not_connected", `No GitHub App installation reaches ${repo}, and the github-token connection is not set.`);
  return { token, app: false, installation_id: null };
}

// ---- tenant Postgres ----------------------------------------------------------------------

export interface PgServer {
  name: "pg-public" | "pg-private";
  host: string;
  user: string;
  password: string;
}

/** Hibernate apps live on the public server (Express has no VNet), Always-on ones on the private one. */
export function pgServer(ctx: Ctx, tier: string): PgServer {
  const name = tier === "always_on" ? "pg-private" : "pg-public";
  const c = ctx.connections?.[name];
  if (!c?.host || !c.admin_user || !c.admin_password) fail("database_not_configured", `The ${name} connection needs host, admin_user and admin_password.`);
  return { name, host: c.host, user: c.admin_user, password: c.admin_password };
}

/** The server a stored database lives on, by its host. */
export function pgServerByHost(ctx: Ctx, host: string): PgServer {
  for (const tier of ["always_on", "hibernate"]) {
    const s = ctx.connections?.[tier === "always_on" ? "pg-private" : "pg-public"];
    if (s?.host === host) return pgServer(ctx, tier);
  }
  return fail("database_not_configured", `No pg-* connection has the host ${host}.`);
}

export const pgUrl = (host: string, user: string, password: string, db: string): string =>
  `postgres://${encodeURIComponent(user)}:${encodeURIComponent(password)}@${host}:5432/${db}?sslmode=require`;

/** One short-lived connection, closed after `fn`. */
export async function withPg<T>(url: string, fn: (sql: SQL) => Promise<T>): Promise<T> {
  const sql = new SQL({ url, max: 1, connectionTimeout: 15, idleTimeout: 5 });
  try {
    return await fn(sql);
  } finally {
    await sql.close();
  }
}

/** A Postgres identifier this control plane made itself (`app_<slug>`), quoted. */
export function ident(name: string): string {
  if (!/^[a-z][a-z0-9_]{0,62}$/.test(name)) fail("invalid_input", `"${name}" is not a database name the control plane made.`);
  return `"${name}"`;
}

// ---- deploys ------------------------------------------------------------------------------

export interface Deploy {
  id: string;
  project_id: string;
  n: number;
  kind: string;
  sha: string | null;
  message: string | null;
  status: string;
  phases: Phase[];
  settings: Settings;
  image: string | null;
  image_digest: string | null;
  revision: string | null;
  acr_run_id: string | null;
  log_link: string | null;
  detection: any;
  rollback_of: string | null;
  project: {
    id: string;
    name: string;
    slug: string;
    repo: string;
    installation_id: number | null;
    tier: string;
    url: string | null;
    current_deploy_id: string | null;
  } | null;
  /** A newer deploy of the same project is queued, running or live, so this one is moot. */
  superseded: boolean;
}

export async function loadDeploy(ctx: Ctx, id: string): Promise<Deploy | null> {
  const { rows } = await ctx.sql(
    `SELECT d.*, p.id AS p_id, p.name AS p_name, p.slug AS p_slug, p.repo AS p_repo, p.installation_id AS p_installation_id,
            p.tier AS p_tier, p.url AS p_url, p.current_deploy_id AS p_current,
            (SELECT COUNT(*) FROM cloud_deploys x WHERE x.project_id = d.project_id AND x.n > d.n
               AND x.status IN ('queued', 'building', 'starting', 'live')) AS newer
     FROM cloud_deploys d LEFT JOIN cloud_projects p ON p.id = d.project_id WHERE d.id = $1`,
    [id],
  );
  const r = rows[0];
  if (!r) return null;
  return {
    id: r.id,
    project_id: r.project_id,
    n: Number(r.n),
    kind: r.kind,
    sha: r.sha,
    message: r.message,
    status: r.status,
    phases: JSON.parse(r.phases_json),
    settings: JSON.parse(r.settings_json),
    image: r.image,
    image_digest: r.image_digest,
    revision: r.revision,
    acr_run_id: r.acr_run_id,
    log_link: r.log_link,
    detection: r.detection_json ? JSON.parse(r.detection_json) : null,
    rollback_of: r.rollback_of,
    project: r.p_id
      ? {
          id: r.p_id,
          name: r.p_name,
          slug: r.p_slug,
          repo: r.p_repo,
          installation_id: r.p_installation_id === null ? null : Number(r.p_installation_id),
          tier: r.p_tier,
          url: r.p_url,
          current_deploy_id: r.p_current,
        }
      : null,
    superseded: Number(r.newer) > 0,
  };
}

/**
 * The deploy, while it is still worth running: in flight, its project there, and not replaced by
 * a newer deploy before its release. Read only: the long steps call it and write nothing (ADR 0027
 * §4 holds a `db` step's transaction until the step ends); `publish/record` marks the rest.
 */
export async function activeDeploy(ctx: Ctx, id: string): Promise<(Deploy & { project: NonNullable<Deploy["project"]> }) | null> {
  const d = await loadDeploy(ctx, id);
  if (!d || !d.project || !["building", "starting"].includes(d.status)) return null;
  // Once released (starting) the app already runs it, so it goes on to live; the newer one follows.
  if (d.superseded && d.status === "building") return null;
  return d as Deploy & { project: NonNullable<Deploy["project"]> };
}

/**
 * For the short `db` steps that record what a long step answered: the deploy while it is in
 * `status`, else null; one a newer deploy replaces before its release is marked superseded here.
 */
export async function recordable(ctx: Ctx, id: string, status: string): Promise<(Deploy & { project: NonNullable<Deploy["project"]> }) | null> {
  const d = await loadDeploy(ctx, id);
  if (!d || !d.project || d.status !== status) return null;
  if (d.superseded && d.status === "building") {
    await ctx.sql("UPDATE cloud_deploys SET status = 'superseded', finished_at = $1 WHERE id = $2 AND status = 'building'", [
      new Date().toISOString(),
      id,
    ]);
    return null;
  }
  return d as Deploy & { project: NonNullable<Deploy["project"]> };
}
