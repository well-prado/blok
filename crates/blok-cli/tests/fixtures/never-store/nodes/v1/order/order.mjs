export default async function execute(input, ctx) {
  const { rows } = await ctx.sql("SELECT state FROM orders WHERE id = $1", [input.id]);
  return { state: rows[0].state };
}
