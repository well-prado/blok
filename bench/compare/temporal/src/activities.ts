import { ApplicationFailure } from "@temporalio/activity";
import pg from "pg";

const pool = new pg.Pool({ connectionString: process.env.DATABASE_URL, max: 10 });

export interface Order {
  id: string;
  customer: string;
  amount: number;
  requestedAt: number;
}

export async function reserve(order: Order): Promise<void> {
  await pool.query(
    "INSERT INTO orders (id, customer, amount, status, requested_at_ms) VALUES ($1, $2, $3, 'reserved', $4) ON CONFLICT (id) DO NOTHING",
    [order.id, order.customer, order.amount, order.requestedAt],
  );
}

export async function charge(order: Order): Promise<string> {
  const answer = await fetch("http://psp:9000/charge", {
    method: "POST",
    headers: { "content-type": "application/json", "idempotency-key": order.id },
    body: JSON.stringify({ id: order.id, amount: order.amount }),
  });
  if (answer.status === 402) throw ApplicationFailure.nonRetryable("The card was declined.", "CardDeclined");
  if (!answer.ok) throw new Error(`PSP answered ${answer.status}`);
  return ((await answer.json()) as { chargeId: string }).chargeId;
}

export async function settle(id: string, status: string, chargeId: string | null): Promise<void> {
  await pool.query(
    "UPDATE orders SET status = $2, charge_id = $3, settled_at_ms = extract(epoch FROM clock_timestamp()) * 1000 WHERE id = $1",
    [id, status, chargeId],
  );
}
