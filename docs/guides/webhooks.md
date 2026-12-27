# Webhooks: receiving and sending

A webhook is an HTTP call one system makes to another when something happens
(a payment succeeded, an order shipped). BLOK covers both directions:

- **Receiving**: an `http` trigger with a `signature` checks the sender's
  signature against the raw body before any step runs, refuses stale or forged
  calls with 401, and runs each delivery once.
- **Sending**: `@blok/webhooks` signs your event, POSTs it to the receiver's URL
  and records the delivery in the project database.

## Commands and files

```bash
blokctl add block @blok/webhooks --db sql
blokctl connection add webhooks --name webhooks --field secret=<signing secret>
```

| Path | What it is |
|---|---|
| `nodes/v1/webhooks/deliver/` | `webhooks/deliver@1`: `{ url, event, payload }` in, `{ deliveryId, status }` out, with its test file. |
| `workflows/v1/webhooks/deliver/deliver.json` | `POST /webhooks/deliver`, admin only. |
| `migrations/NNNN_blok_webhooks.sql` | The `blok_webhook_deliveries` table. |

Receiving needs no block: the signature check is part of the `http` trigger.

## Example, part 1: receive a signed webhook

```bash guide-test
blokctl init hooks --runtimes runtime.nodejs
cd hooks
```

The route names the scheme and the **environment variable** that holds the
secret (never the secret itself). `standard` is
[Standard Webhooks](https://www.standardwebhooks.com/) (also Svix); `stripe`,
`github` and a plain `hmac` (with `header`, `prefix`, `encoding`) are the other
schemes.

```json file=workflows/v1/partner-hook/partner-hook.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "partner-hook",
  "description": "Receives a partner's signed order events.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/hooks/partner",
      "signature": { "scheme": "standard", "secret": "PARTNER_WEBHOOK_SECRET" }
    }
  },
  "steps": [
    {
      "name": "event",
      "node": "data/map@1",
      "inputs": { "value": { "type": "${request.body.type}", "order": "${request.body.id}" } }
    }
  ],
  "result": { "received": "${event.value.type}" }
}
```

Start the app with the secret in its environment. Then sign a delivery the way
a sender does: HMAC-SHA256 of `<id>.<timestamp>.<body>` under the base64 part of
the `whsec_` secret.

```bash guide-test
blokctl check
export PARTNER_WEBHOOK_SECRET="whsec_$(openssl rand -base64 24)"  # a fresh test secret
blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health

BODY='{"type": "order.paid", "id": "ord_1"}'
ID=msg_1
TS=$(date +%s)
KEY=$(printf %s "${PARTNER_WEBHOOK_SECRET#whsec_}" | base64 -d | od -An -tx1 | tr -d ' \n')
SIG=$(printf '%s.%s.%s' "$ID" "$TS" "$BODY" \
  | openssl dgst -sha256 -mac HMAC -macopt "hexkey:$KEY" -binary | base64)

send() {
  curl -s -X POST http://127.0.0.1:3000/hooks/partner -H 'content-type: application/json' \
    -H "webhook-id: $ID" -H "webhook-timestamp: $TS" -H "webhook-signature: v1,$1" -d "$BODY"
}
send "$SIG" | grep '"received":"order.paid"'
send "$SIG" | grep '"status":"duplicate"'
send "AAAA" | grep '"error":"invalid_signature"'
```

The second call is the same delivery sent again: BLOK answers
`200 {"status": "duplicate"}` and runs nothing. A delivery that failed is not
remembered, so the sender's retry runs again. When one event can arrive in
several deliveries (two ids), deduplicate on the event's own id with the
built-in `once/claim@1` node (`{ "key": "partner:${request.body.id}" }`, then
`"if": "${seen.first}"` on the steps that act).

## Example, part 2: send webhooks with `@blok/webhooks`

```bash guide-test
blokctl add block @blok/webhooks --db sql
blokctl connection add webhooks --name webhooks --field secret=whsec_outbound_test --field allowPrivate=true
blokctl check
blokctl test webhooks/deliver@1
```

To have a receiver for this example, the app delivers to a route of its own:

```json file=workflows/v1/inbox/inbox.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "inbox",
  "description": "A receiver for this example: answers the event it got.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "POST", "path": "/hooks/inbox" } },
  "steps": [
    { "name": "got", "node": "data/map@1", "inputs": { "value": { "event": "${request.body.event}" } } }
  ],
  "result": "${got.value}"
}
```

```bash guide-test
blokctl check
sleep 1   # dev reloads the new workflows and applies the block's migration
curl -s -X POST http://127.0.0.1:3000/webhooks/deliver \
  -H 'authorization: Bearer dev:admin' -H 'content-type: application/json' \
  -d '{"url": "http://127.0.0.1:3000/hooks/inbox", "event": "order.shipped", "payload": {"id": "ord_1"}}' \
  | grep '"status":200'
kill %1
```

Each delivery carries `x-blok-event`, `x-blok-delivery` and
`x-blok-signature: t=<unix>,v1=<hex>`, where `<hex>` is HMAC-SHA256 of
`<t>.<body>` under the connection's `secret`. Give your receivers that secret
and that rule to check it; another BLOK app checks it with a webhook trigger
whose signature `"scheme"` is `"blok"` (five minutes of clock skew, idempotency
keyed on `x-blok-delivery`).

## Pitfalls

- **Check the signature on the raw body.** BLOK does it before parsing; never
  verify a re-serialized `request.body` yourself.
- **Keep secrets in the environment or a connection**, never in the workflow.
- **`allowPrivate=true` is for development.** Without it the block refuses
  loopback and private addresses, so a user-supplied URL cannot reach your
  internal network; cloud metadata addresses are always refused.
- **Deliver from a queue in production.** A receiver can be slow or down; a
  queued job retries with backoff (see the [queues guide](queues.md)).
- **Answer fast.** Senders time out (often after 5-10 s); queue the slow work and
  answer 200.

## Reference

- [ADR 0028: idempotency and rate limits](../architecture/adr-0028-http-idempotency-and-rate-limits.md),
  [ADR 0044: blocks v2](../architecture/adr-0044-blocks-v2.md),
  [security model](../history/architecture/security-model.md),
  [trigger system](../history/architecture/trigger-system.md)
- [CLI reference](../reference/cli.md), [workflow reference](../reference/workflow.md),
  [versioning](../releases/versioning.md)
