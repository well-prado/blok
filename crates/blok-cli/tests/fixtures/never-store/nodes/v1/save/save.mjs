export default async function execute(input, ctx) {
  await ctx.sql("INSERT INTO sizes (id, bytes) VALUES ($1, $2)", [input.id, input.text.length]);
  return { id: input.id, text: `${input.text}-SAVED` };
}
