// Official @blok/billing durable invoice recorder (adapter: {{ADAPTER}}).
// Invoices live in the project database (`ctx.sql`), shared by every replica of the server.
// Its tables come from the block's migration (migrations/NNNN_blok_billing.sql); it runs no DDL.
import { randomUUID } from "node:crypto";

export default async function execute(input, ctx) {
  const amount = Number(input.amount);
  if (!Number.isInteger(amount) || amount <= 0) {
    const err = new Error("Invoice amount must be a positive integer (in minor currency units).");
    err.code = "invalid_input";
    throw err;
  }
  const currency = String(input.currency || "USD").trim().toUpperCase().slice(0, 3);
  const invoiceId = `inv_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  await ctx.sql(
    "INSERT INTO blok_invoices (id, amount_cents, currency, status, adapter, created_at) VALUES ($1, $2, $3, 'recorded', $4, $5)",
    [invoiceId, amount, currency, "{{ADAPTER}}", new Date(ctx.now ?? Date.now()).toISOString()],
  );
  return { invoiceId };
}
