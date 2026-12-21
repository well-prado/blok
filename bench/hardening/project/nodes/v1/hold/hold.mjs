export default async function execute(input, ctx) {
  await ctx.sql("INSERT INTO holds (id, at_ms) VALUES ($1, $2)", [input.id, Date.now()]);
  if (input.ms > 0) await new Promise((done) => setTimeout(done, input.ms));
  const rows = await ctx.sql("SELECT COUNT(*) AS n FROM holds WHERE id = $1", [input.id]);
  return { found: Number(rows[0]?.n ?? rows.rows?.[0]?.n ?? 0) };
}
