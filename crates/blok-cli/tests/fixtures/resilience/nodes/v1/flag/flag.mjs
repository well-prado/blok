export default async function execute(input, ctx) {
  return { value: (await ctx.kv.get(input.key)) ?? null };
}
