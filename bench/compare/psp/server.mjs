// The payment provider every durable contender calls: 20 ms an answer, 402 for an amount of 13, and one
// charge per Idempotency-Key (GET /charges tells how many it made).
import { createServer } from "node:http";
const charges = new Map();
createServer((req, res) => {
  const answer = (status, body) => res.writeHead(status, { "content-type": "application/json" }).end(JSON.stringify(body));
  if (req.method === "GET") return answer(200, { charges: charges.size });
  let raw = "";
  req.on("data", (c) => (raw += c)).on("end", () => setTimeout(() => {
    const { amount } = JSON.parse(raw);
    if (amount === 13) return answer(402, { error: "card_declined" });
    const key = req.headers["idempotency-key"];
    if (!charges.has(key)) charges.set(key, `ch_${charges.size + 1}`);
    answer(200, { chargeId: charges.get(key) });
  }, 20));
}).listen(9000);
