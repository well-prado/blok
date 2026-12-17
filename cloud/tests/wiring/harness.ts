// A node's ctx over an in-memory SQLite with the app's migrations, so block E's nodes run in
// `bun test` without blokctl: `ctx.sql(text, params)` and the list form (one transaction, with
// `expect: { rows }` throwing sql_expect_failed), as the host lends them (ADR 0020, 0027).
import { Database } from "bun:sqlite";
import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";

const MIGRATIONS = join(import.meta.dir, "../../migrations");
export const ROOT_KEY = Buffer.alloc(32, 7).toString("base64");
/** Fake admin logins: build/start only reads the hosts. */
export const PG = {
  "pg-public": { host: "public.example", admin_user: "admin", admin_password: "x" },
  "pg-private": { host: "private.example", admin_user: "admin", admin_password: "x" },
};

type Statement = { sql: string; params?: unknown[]; expect?: { rows: number } };

export function testDb() {
  const db = new Database(":memory:");
  for (const file of readdirSync(MIGRATIONS).filter((f) => f.endsWith(".sql")).sort()) db.exec(readFileSync(join(MIGRATIONS, file), "utf8"));
  // The host's queue table (crates/blok-store-sql/src/schema.rs).
  db.exec(`CREATE TABLE blok_dispatch (id TEXT PRIMARY KEY, queue TEXT NOT NULL, payload_json TEXT NOT NULL, status TEXT NOT NULL,
    claimed_by TEXT, lease_until_ms BIGINT, attempts BIGINT NOT NULL, created_at_ms BIGINT NOT NULL)`);
  const one = (s: Statement) => {
    const q = db.query(s.sql.replace(/\$(\d+)/g, "?$1"));
    const params = (s.params ?? []) as any[];
    if (/^\s*(SELECT|WITH)\b/i.test(s.sql)) return { rows: q.all(...params) as any[], rowsAffected: 0 };
    const { changes } = q.run(...params);
    if (s.expect && changes !== s.expect.rows) throw Object.assign(new Error("expectation failed"), { code: "sql_expect_failed" });
    return { rows: [] as any[], rowsAffected: changes };
  };
  const sql = async (text: string | Statement[], params?: unknown[]) =>
    Array.isArray(text) ? db.transaction(() => text.map(one))() : one({ sql: text, params });
  return { db, sql, rows: (text: string, ...p: any[]) => db.query(text).all(...p) as any[] };
}

export type TestDb = ReturnType<typeof testDb>;

export function ctxFor(t: TestDb, connections: Record<string, any> = {}, extra: Record<string, unknown> = {}) {
  return { sql: t.sql, connections: { "root-key": { key: ROOT_KEY }, ...connections }, stepStarts: 1, ...extra };
}

const PHASES = JSON.stringify(["build", "start", "live"].map((name) => ({ name, status: "pending", started_at: null, finished_at: null })));

export function project(t: TestDb, id: string, extra: Record<string, unknown> = {}) {
  const p = { id, name: id, slug: id, repo: "acme/app", branch: "main", root_dir: "", tier: "hibernate", region: "centralus", status: "deploying", url: null, current_deploy_id: null, ...extra };
  t.db.query(
    `INSERT INTO cloud_projects (id, name, slug, repo, branch, root_dir, tier, region, status, url, current_deploy_id, created_at)
     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, '2026-12-17T00:00:00.000Z')`,
  ).run(p.id, p.name, p.slug, p.repo, p.branch, p.root_dir, p.tier, p.region, p.status, p.url, p.current_deploy_id);
}

export function deploy(t: TestDb, id: string, projectId: string, n: number, extra: Record<string, any> = {}) {
  const d = {
    kind: "manual",
    sha: null,
    status: "queued",
    settings: { branch: "main", root_dir: "", plan: "hibernate", region: "centralus", env: [], connections: [] },
    image: null,
    revision: null,
    rollback_of: null,
    detection: null,
    phases: PHASES,
    ...extra,
  };
  t.db.query(
    `INSERT INTO cloud_deploys (id, project_id, n, kind, sha, branch, status, phases_json, image, revision, settings_json, detection_json, rollback_of, created_at)
     VALUES (?1, ?2, ?3, ?4, ?5, 'main', ?6, ?7, ?8, ?9, ?10, ?11, ?12, '2026-12-17T00:00:00.000Z')`,
  ).run(id, projectId, n, d.kind, d.sha, d.status, d.phases, d.image, d.revision, JSON.stringify(d.settings), d.detection ? JSON.stringify(d.detection) : null, d.rollback_of);
}
