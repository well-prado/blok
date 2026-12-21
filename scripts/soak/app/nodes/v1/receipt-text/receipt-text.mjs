export default async function execute(input) {
  return { text: `Order ${input.id}: ${(input.amount / 100).toFixed(2)}` };
}
