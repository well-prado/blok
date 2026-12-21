import Fastify from "fastify";
import { Inngest, NonRetriableError } from "inngest";
import { fastifyPlugin } from "inngest/fastify";
import pg from "pg";

interface Order {
  id: string;
  customer: string;
  amount: number;
  requestedAt: number;
}

const pool = new pg.Pool({ connectionString: process.env.DATABASE_URL, max: 10 });
const inngest = new Inngest({ id: "compare" });

const settle = (id: string, status: string, chargeId: string | null) =>
  pool.query(
    "UPDATE orders SET status = $2, charge_id = $3, settled_at_ms = extract(epoch FROM clock_timestamp()) * 1000 WHERE id = $1",
    [id, status, chargeId],
  );

const checkout = inngest.createFunction(
  {
    id: "checkout",
    retries: 4,
    triggers: [{ event: "checkout/requested" }],
    onFailure: async ({ event, step }) => {
      const order = event.data.event.data as Order;
      await step.run("release", async () => { await settle(order.id, "released", null); });
    },
  },
  async ({ event, step }) => {
    const order = event.data as Order;
    await step.run("reserve", async () => {
      await pool.query(
        "INSERT INTO orders (id, customer, amount, status, requested_at_ms) VALUES ($1, $2, $3, 'reserved', $4) ON CONFLICT (id) DO NOTHING",
        [order.id, order.customer, order.amount, order.requestedAt],
      );
    });
    const chargeId = await step.run("charge", async () => {
      const answer = await fetch("http://psp:9000/charge", {
        method: "POST",
        headers: { "content-type": "application/json", "idempotency-key": order.id },
        body: JSON.stringify({ id: order.id, amount: order.amount }),
      });
      if (answer.status === 402) throw new NonRetriableError("The card was declined.");
      if (!answer.ok) throw new Error(`PSP answered ${answer.status}`);
      return ((await answer.json()) as { chargeId: string }).chargeId;
    });
    await step.run("settle", async () => { await settle(order.id, "paid", chargeId); });
  },
);

const body = {
  type: "object", additionalProperties: false, required: ["id", "customer", "amount", "requestedAt"],
  properties: { id: { type: "string" }, customer: { type: "string" }, amount: { type: "integer" }, requestedAt: { type: "integer" } },
};
const app = Fastify();
app.post<{ Body: Order }>("/checkout", { schema: { body } }, async (request, reply) => {
  await inngest.send({ id: request.body.id, name: "checkout/requested", data: request.body });
  return reply.code(202).send({ id: request.body.id });
});
await app.register(fastifyPlugin, { client: inngest, functions: [checkout], options: {} });
await app.listen({ port: 8080, host: "0.0.0.0" });
