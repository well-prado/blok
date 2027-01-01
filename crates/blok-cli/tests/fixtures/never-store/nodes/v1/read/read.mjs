export default async function execute(input, ctx) {
  ctx.log.info(`read ${input.text}`, { text: input.text });
  console.log("printed", input.text);
  return { text: `${input.text}-OUT` };
}
