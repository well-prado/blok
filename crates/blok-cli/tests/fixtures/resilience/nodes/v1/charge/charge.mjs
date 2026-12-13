// The table is created by the test before any load: CREATE TABLE IF NOT EXISTS races in parallel.
export default async function execute(input, ctx) {
  await ctx.sql(
    "INSERT INTO res_charges (order_id, step, run_id, at_ms) VALUES ($1, $2, $3, $4)",
    [input.order, input.step, ctx.runId ?? "", Date.now()],
  );
  if (input.holdMs) {
    await new Promise((done) => setTimeout(done, input.holdMs));
  }
  return { recorded: true };
}
