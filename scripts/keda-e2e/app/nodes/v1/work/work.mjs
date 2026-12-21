import { hostname } from "node:os";

export default async function execute(input, ctx) {
  await new Promise((resolve) => setTimeout(resolve, input.ms));
  const pod = hostname();
  await ctx.sql("INSERT INTO done (job, pod, at_ms) VALUES ($1, $2, $3)", [input.job, pod, Date.now()]);
  return { pod };
}
