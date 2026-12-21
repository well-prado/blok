// Official @blok/queue durable job producer (adapter: {{ADAPTER}}).
// Inserts the job into the server's own `blok_dispatch` table (`ctx.sql`), so `blokctl serve
// --workers` on any replica claims and runs it with retries and concurrency leases.
import { randomUUID } from "node:crypto";

export default async function execute(input, ctx) {
  const queue = String(input.queue || "").trim();
  if (!queue) {
    const err = new Error("Queue name is required.");
    err.code = "invalid_input";
    throw err;
  }
  const jobId = `job_${randomUUID().replace(/-/g, "").slice(0, 16)}`;
  await ctx.sql(
    "INSERT INTO blok_dispatch (id, queue, payload_json, status, claimed_by, lease_until_ms, attempts, created_at_ms) VALUES ($1, $2, $3, 'pending', NULL, NULL, 0, $4)",
    [jobId, queue, JSON.stringify(input.payload ?? {}), (ctx.now ?? Date.now())],
  );
  return { jobId };
}
