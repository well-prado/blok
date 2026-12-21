export default async function execute(input, ctx) {
  await ctx.sql("INSERT INTO seen (off, n, at_ms) VALUES ($1, $2, $3)", [input.offset, input.n, Date.now()]);
  await new Promise((done) => setTimeout(done, 25));
  return { ok: true };
}
