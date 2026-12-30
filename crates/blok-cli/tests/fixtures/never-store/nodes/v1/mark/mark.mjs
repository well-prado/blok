export default async function execute(input, ctx) {
  await ctx.sql("UPDATE orders SET state = 'sent' WHERE id = $1 AND id <> 'stays'", [input.id]);
  return { ok: true };
}
