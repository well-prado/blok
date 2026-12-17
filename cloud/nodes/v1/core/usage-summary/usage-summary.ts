export default async function execute(_input: unknown, ctx: any) {
  const [byStatus, deploys] = await ctx.sql([
    { sql: "SELECT status, COUNT(*) AS n FROM cloud_projects GROUP BY status", params: [] },
    { sql: "SELECT COUNT(*) AS n FROM cloud_deploys", params: [] },
  ]);
  const count: Record<string, number> = Object.fromEntries(byStatus.rows.map((r: any) => [r.status, Number(r.n)]));
  return {
    projects: Object.values(count).reduce((a, b) => a + b, 0),
    deploying: count.deploying ?? 0,
    running: count.running ?? 0,
    asleep: count.asleep ?? 0,
    failed: count.failed ?? 0,
    deploys: Number(deploys.rows[0].n),
    cost: null,
  };
}
