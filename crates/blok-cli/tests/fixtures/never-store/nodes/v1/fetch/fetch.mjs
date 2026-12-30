export default async function execute(input, ctx) {
  const text = `FETCHED-${input.ref.toUpperCase()}-CONTENT`;
  ctx.log.warn("fetched", { text });
  return { text };
}
