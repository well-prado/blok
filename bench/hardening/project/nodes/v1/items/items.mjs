export default async function execute(input) {
  return { items: Array.from({ length: input.n }, (_, i) => ({ i, sku: `sku-${i}`, cents: i * 7 })) };
}
