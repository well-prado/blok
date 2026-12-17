import { unseal } from "../../../../lib/seal.ts";
import { pgUrl, rootKey, withPg } from "../../../../lib/wiring/context.ts";
import { type TenantState, wakes } from "../../../../lib/wiring/deploy.ts";

const WAKE_TIMEOUT_MS = 60_000;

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

async function tickProject(p: any, key: CryptoKey, now: number) {
  const tenant = p.server ? await tenantState(p, key, now) : { runs: [], queued: 0 };
  const crons = (p.detection_json ? JSON.parse(p.detection_json).crons : null) ?? [];
  const { due, upcoming } = wakes(now, tenant, crons);
  let status = 0;
  // GET /ready wakes a scaled-to-zero app and answers once it is ready.
  if (due.length) status = await fetch(`${p.url}/ready`, { signal: AbortSignal.timeout(WAKE_TIMEOUT_MS) }).then((r) => r.status, () => 0);
  const wokeAt = status === 200 ? new Date().toISOString() : null;
  const row = (woke_at: string | null) => (w: any) => ({ project_id: p.id, at: new Date(w.at).toISOString(), kind: w.kind, target: w.target, reason: w.reason, woke_at });
  return { rows: [...upcoming.map(row(null)), ...due.map(row(wokeAt))], woke: due.length ? { project_id: p.id, reasons: due.map((w) => w.reason), status } : null };
}

/**
 * Each minute: wakes every Hibernate app that has a run due, queued jobs, or a cron about to
 * fire. Reads only (the wakes take up to a minute); clock/record stores the wakes it answers.
 */
export default async function execute(_input: unknown, ctx: any) {
  const now = Date.now();
  const { rows } = await ctx.sql(
    `SELECT p.id, p.url, d.detection_json, b.server, b.db_name, b.role, b.password_sealed
     FROM cloud_projects p JOIN cloud_deploys d ON d.id = p.current_deploy_id LEFT JOIN cloud_databases b ON b.project_id = p.id
     WHERE p.tier = 'hibernate' AND p.url IS NOT NULL`,
  );
  const out = { now: new Date(now).toISOString(), checked: rows.length, projects: rows.map((p: any) => p.id), wakes: [] as any[], woke: [] as any[], errors: [] as any[] };
  if (!rows.length) return out;
  const key = await rootKey(ctx);
  const results = await Promise.allSettled(rows.map((p: any) => tickProject(p, key, now)));
  results.forEach((r, i) => {
    if (r.status === "rejected") out.errors.push({ project_id: rows[i].id, error: String(r.reason?.message ?? r.reason).slice(0, 300) });
    else {
      out.wakes.push(...r.value.rows);
      if (r.value.woke) out.woke.push(r.value.woke);
    }
  });
  return out;
}
