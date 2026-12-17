// Starter handler for @blok/billing (adapter: sql). Customize freely!
export default async function execute(input) {
  return { invoiceId: `inv_sql_${input.amount}_${Date.now()}` };
}
