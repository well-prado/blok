export default async function execute(input, ctx) {
  await ctx.sql("INSERT INTO notes (id, body) VALUES ($1, $2)", [input.id, input.body]);
  const found = await ctx.sql("SELECT id, body FROM notes WHERE id = $1", [input.id]);
  const total = await ctx.sql("SELECT count(*) AS n FROM notes", []);
  const rows = found.rows ?? found;
  const all = total.rows ?? total;
  return { rows, total: Number(all[0].n) };
}
