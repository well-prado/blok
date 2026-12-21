const labels = ["Subtotal", "Discount", "Tax", "Shipping", "Total"];

export default async function execute(input) {
  const lines = input.lines.map((line) => `${line.quantity} x ${line.name}`);
  const totals = labels.map((label, i) => `${label} ${input.texts[i]}`);
  return { text: [`Order ${input.reference}`, ...lines, ...totals, input.greeting].join("\n") };
}
