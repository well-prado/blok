# Billing and money

Code that moves money has to survive the things a network does: a client that
times out and sends the request again, a provider that charges but never
answers, a retry that runs a step twice. BLOK gives you the pieces to make that
safe, and blocks that use them:

| Piece | What it is for |
|---|---|
| `@blok/billing` | Invoices in the project database: `billing/record-invoice@1`, `POST /billing/checkout`. |
| `@blok/ledger` | A double-entry ledger: balanced postings, balances, holds (wallets, credits, marketplaces). |
| `@blok/stripe` | A sandboxed Stripe charge (WASI 0.2): `blokctl install @blok/stripe --require-provenance`. |
| `"idempotency"` on a route | A repeated `Idempotency-Key` gets the stored answer instead of a second run. |
| `"rateLimit"` on a route | Answers 429 past a limit per caller or IP. |
| `money/*@1` built-in nodes | Integer cents, never floats: `format`, `parse`, `allocate`, `apply-fee`, `convert`, `sum`. |
| `ctx.stepKey` | A key that is the same on every retry of a step: pass it to the payment provider as its idempotency key. |
| `"properties"` in a contract | Rules `blokctl test --properties` checks on generated inputs (ADR 0040). |

## Example: invoice an order exactly once

```bash guide-test
blokctl init store --runtimes runtime.nodejs
cd store
blokctl add block @blok/billing --db sql
blokctl test billing/record-invoice@1
```

The route below records the invoice, works out in integer cents what the store
keeps after the card fee, and is guarded: the client must send an `Idempotency-Key`, a repeated
key replays the first answer, and a caller can try at most ten times a minute.

```json file=workflows/v1/invoice/invoice.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "InvoiceOrder",
  "description": "Records the invoice of an order and what the store keeps after a 2.9% + 30 cent card fee.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/orders/:id/invoice",
      "status": 201,
      "auth": { "mode": "required" },
      "idempotency": { "required": true, "ttl": "24h" },
      "rateLimit": { "limit": 10, "per": "1m", "by": "subject" },
      "body": {
        "type": "object",
        "properties": { "amountCents": { "type": "integer", "minimum": 1 } },
        "required": ["amountCents"],
        "additionalProperties": false
      },
      "errors": { "invalid_input": 400, "invalid_amount": 400, "fee_exceeds_amount": 400, "overflow": 400 }
    }
  },
  "steps": [
    {
      "name": "fee",
      "node": "money/apply-fee@1",
      "inputs": { "amount": "${request.body.amountCents}", "bps": 290, "fixed": 30 }
    },
    {
      "name": "invoice",
      "node": "billing/record-invoice@1",
      "inputs": { "amount": "${request.body.amountCents}", "currency": "USD" }
    }
  ],
  "result": { "invoiceId": "${invoice.invoiceId}", "feeCents": "${fee.fee}", "netCents": "${fee.net}" }
}
```

```bash guide-test
blokctl check
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health

invoice() {
  curl -s -X POST http://127.0.0.1:3000/orders/ord_1/invoice -H 'authorization: Bearer dev:ana' \
    -H 'content-type: application/json' "$@"
}
FIRST=$(invoice -H 'Idempotency-Key: ord_1-invoice' -d '{"amountCents": 10000}')
echo "$FIRST" | grep '"netCents":9680'

# The client timed out and sends the same request again: same invoice, nothing recorded twice.
test "$(invoice -H 'Idempotency-Key: ord_1-invoice' -d '{"amountCents": 10000}')" = "$FIRST"

# The same key with another body is refused, and so is a request without a key.
test "$(invoice -o /dev/null -w '%{http_code}' -H 'Idempotency-Key: ord_1-invoice' -d '{"amountCents": 1}')" = 422
test "$(invoice -o /dev/null -w '%{http_code}' -d '{"amountCents": 10000}')" = 400
kill %1
```

## Charging a card: pass `ctx.stepKey`

A step that calls a payment provider can run twice: the process may crash after
the provider charged but before the answer was saved, and the durable run then
retries the step. Send `ctx.stepKey` (the same on every retry of that step in
that run) as the provider's idempotency key, and the provider charges once:

```js
export default async function execute(input, ctx) {
  const res = await fetch("https://api.psp.example/charges", {
    method: "POST",
    headers: {
      authorization: `Bearer ${ctx.connections.psp.apiKey}`,
      "idempotency-key": ctx.stepKey,
    },
    body: JSON.stringify({ amount: input.amountCents, currency: "usd" }),
  });
  // ...
}
```

Declare such a node's effect as `"payment"` (or `"money"`). `blokctl check` then
warns (`money-guard`) on any route that reaches it without `idempotency` and
`rateLimit`, and (`no-undo`) when a later step can fail and the charge has no
`undo` to refund it ([ADR 0041](../architecture/adr-0041-workflow-verification.md)).
List the errors that mean "nothing was charged" (an outage, a rate limit) in the
contract's `"retryable"`; any other error fails the run at once.

A form's empty input is no value, so `amount=` reaches the workflow as if the amount had not been
sent. On a refund, where no amount means the whole sale, that gives everything back. A route that
programs call says it takes JSON only:

```json
"trigger": { "http": {
  "method": "POST", "path": "/payments/:id/refunds",
  "accept": "application/json",
  "body": { "type": "object", "properties": { "amount": { "type": "integer", "minimum": 1 } } }
} }
```

A form then answers 415 `unsupported_media_type`, and `""` for the amount answers 422 even when a
page's form sent it as JSON. `money-guard` also warns about an optional number, or one that may be null, in
the body of a money route that still takes forms. For this a route that requires an `Idempotency-Key`
is a money route too, whatever effects its nodes declare. A `default` says what no value means.

## Pitfalls

- **Never use floats for money.** Amounts are integer minor units (cents); the
  `money/*@1` nodes round explicitly and fail with `overflow` instead of wrapping.
- **Idempotency keys come from the client**, one per intended operation (an
  order id plus an action), not one per HTTP attempt.
- **A key is per route and per caller**; with another body it answers 422, while
  the first request still runs it answers 409.
- **Recurring billing is a queue, not a loop.** Claim due subscriptions and queue
  one charge job each in one `transaction` block (see the [queues guide](queues.md);
  `blokctl add recipe recurring-billing` ejects a complete example).
- **Give money nodes properties** (`"holds": "output.net + output.fee == input.amount"`)
  and run `blokctl test --properties`.

## Reference

- [ADR 0028: HTTP idempotency and rate limits](../architecture/adr-0028-http-idempotency-and-rate-limits.md),
  [ADR 0040: node properties](../architecture/adr-0040-node-properties.md),
  [ADR 0041: workflow verification](../architecture/adr-0041-workflow-verification.md),
  [ADR 0043: proved nodes](../architecture/adr-0043-proved-nodes.md),
  [ADR 0022: durable runs](../architecture/adr-0022-durable-runs-v2.md)
- [CLI reference](../reference/cli.md), [workflow reference](../reference/workflow.md),
  [contract reference](../reference/contract.md), [versioning](../releases/versioning.md)
