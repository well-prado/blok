export default async function execute(input) {
  await new Promise((done) => setTimeout(done, input.ms));
  return { waited: input.ms };
}
