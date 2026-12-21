import { Client, Connection } from "@temporalio/client";
import { NativeConnection, Worker } from "@temporalio/worker";
import Fastify from "fastify";
import { fileURLToPath } from "node:url";
import * as activities from "./activities.js";
import type { Order } from "./activities.js";
import type { checkout } from "./workflows.js";

const address = "temporal:7233";
const worker = await Worker.create({
  connection: await NativeConnection.connect({ address }),
  taskQueue: "checkout",
  workflowsPath: fileURLToPath(new URL("./workflows.js", import.meta.url)),
  activities,
});
const client = new Client({ connection: await Connection.connect({ address }) });

const body = {
  type: "object", additionalProperties: false, required: ["id", "customer", "amount", "requestedAt"],
  properties: { id: { type: "string" }, customer: { type: "string" }, amount: { type: "integer" }, requestedAt: { type: "integer" } },
};
const app = Fastify();
app.post<{ Body: Order }>("/checkout", { schema: { body } }, async (request, reply) => {
  await client.workflow.start<typeof checkout>("checkout", { taskQueue: "checkout", workflowId: request.body.id, args: [request.body] });
  return reply.code(202).send({ id: request.body.id });
});
await app.listen({ port: 8080, host: "0.0.0.0" });
await worker.run();
