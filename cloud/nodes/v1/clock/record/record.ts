const KEEP_MS = 7 * 86_400_000;

type Wake = { project_id: string; at: string; kind: string; target: string; reason: string; woke_at: string | null };

/** Stores the wakes clock/tick planned and made, and forgets planned ones that passed and old history. */
export default async function execute(input: { now: string; projects?: string[]; wakes?: Wake[] }, ctx: any) {
  const now = Date.parse(input.now);
  const statements: any[] = [];
  for (const pid of input.projects ?? []) {
    statements.push(
      // A planned wake that passed without being due any more (a run that ended).
      { sql: "DELETE FROM cloud_wakes WHERE project_id = $1 AND woke_at IS NULL AND at < $2", params: [pid, input.now] },
      { sql: "DELETE FROM cloud_wakes WHERE project_id = $1 AND at < $2", params: [pid, new Date(now - KEEP_MS).toISOString()] },
    );
  }
  for (const w of input.wakes ?? []) {
    statements.push({
      sql: `INSERT INTO cloud_wakes (project_id, at, kind, target, reason, woke_at) SELECT $1, $2, $3, $4, $5, $6
            WHERE EXISTS (SELECT 1 FROM cloud_projects WHERE id = $1)
            ON CONFLICT (project_id, kind, target, at) DO UPDATE SET woke_at = COALESCE(cloud_wakes.woke_at, excluded.woke_at)`,
      params: [w.project_id, w.at, w.kind, w.target, w.reason, w.woke_at],
    });
  }
  if (statements.length) await ctx.sql(statements);
  return { stored: (input.wakes ?? []).length };
}
