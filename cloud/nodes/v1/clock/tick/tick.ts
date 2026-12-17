import { unseal } from "../../../../lib/seal.ts";
import { pgUrl, rootKey, withPg } from "../../../../lib/wiring/context.ts";
import { type TenantState, type Wake, wakes } from "../../../../lib/wiring/deploy.ts";

const WAKE_TIMEOUT_MS = 60_000;
const KEEP_MS = 7 * 86_400_000;

/** The tenant's own view of what is due, read with its own login; nothing before its first boot. */
async function tenantState(db: any, key: CryptoKey, now: number): Promise<TenantState> {
  const url = pgUrl(db.server, db.role, await unseal(key, db.password_sealed), db.db_name);
  try {
    return await withPg(url, async (sql) => {
      const runs = await sql`SELECT run_id, next_at_ms FROM blok_runs
        WHERE status IN ('waiting', 'running') AND next_at_ms IS NOT NULL AND next_at_ms <= ${now + 86_400_000}
        ORDER BY next_at_ms LIMIT 20`;
      const [q] = await sql`SELECT COUNT(*) AS n FROM blok_dispatch
        WHERE status = 'pending' OR (status = 'claimed' AND lease_until_ms <= ${now})`;
      return { runs: runs.map((r: any) => ({ run_id: r.run_id, next_at_ms: Number(r.next_at_ms) })), queued: Number(q.n) };
    });
  } catch (e: any) {
    if (/does not exist/.test(String(e?.message))) return { runs: [], queued: 0 }; // the app never booted
    throw e;
  }
}

const row = (pid: string, w: Wake, wokeAt: string | null) => ({
  sql: `INSERT INTO cloud_wakes (project_id, at, kind, target, reason, woke_at) VALUES ($1, $2, $3, $4, $5, $6)
        ON CONFLICT (project_id, kind, target, at) DO UPDATE SET woke_at = COALESCE(cloud_wakes.woke_at, excluded.woke_at)`,
  params: [pid, new Date(w.at).toISOString(), w.kind, w.target, w.reason, wokeAt],
});

async function tickProject(ctx: any, p: any, key: CryptoKey, now: number) {
  const tenant = p.server ? await tenantState(p, key, now) : { runs: [], queued: 0 };
  const crons = (p.detection_json ? JSON.parse(p.detection_json).crons : null) ?? [];
  const { due, upcoming } = wakes(now, tenant, crons);
  let status = 0;
  if (due.length) {
    // GET /ready wakes a scaled-to-zero app and answers once it is ready.
    status = await fetch(`${p.url}/ready`, { signal: AbortSignal.timeout(WAKE_TIMEOUT_MS) }).then((r) => r.status, () => 0);
  }
  const wokeAt = status === 200 ? new Date().toISOString() : null;
  await ctx.sql([
    // Planned wakes that passed without being due any more (a run that ended), and old history.
    { sql: "DELETE FROM cloud_wakes WHERE project_id = $1 AND woke_at IS NULL AND at < $2", params: [p.id, new Date(now).toISOString()] },
    { sql: "DELETE FROM cloud_wakes WHERE project_id = $1 AND at < $2", params: [p.id, new Date(now - KEEP_MS).toISOString()] },
    ...upcoming.map((w) => row(p.id, w, null)),
    ...due.map((w) => row(p.id, w, wokeAt)),
  ]);
  return due.length ? { project_id: p.id, reasons: due.map((w) => w.reason), status } : null;
}

/** Each minute: wake every Hibernate app that has a run due, queued jobs, or a cron about to fire. */
export default async function execute(_input: unknown, ctx: any) {
  const now = Date.now();
  const { rows } = await ctx.sql(
    `SELECT p.id, p.url, d.detection_json, b.server, b.db_name, b.role, b.password_sealed
     FROM cloud_projects p JOIN cloud_deploys d ON d.id = p.current_deploy_id LEFT JOIN cloud_databases b ON b.project_id = p.id
     WHERE p.tier = 'hibernate' AND p.url IS NOT NULL`,
  );
  if (!rows.length) return { checked: 0, woke: [], errors: [] };
  const key = await rootKey(ctx);
  const results = await Promise.allSettled(rows.map((p: any) => tickProject(ctx, p, key, now)));
  return {
    checked: rows.length,
    woke: results.flatMap((r) => (r.status === "fulfilled" && r.value ? [r.value] : [])),
    errors: results.flatMap((r, i) => (r.status === "rejected" ? [{ project_id: rows[i].id, error: String(r.reason?.message ?? r.reason).slice(0, 300) }] : [])),
  };
}
