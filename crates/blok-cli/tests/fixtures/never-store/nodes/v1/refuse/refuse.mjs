export default async function execute(input) {
  const err = new Error(`cannot take ${input.text}`);
  if (input.how !== "bug") err.code = input.how;
  err.details = { text: input.text };
  throw err;
}
