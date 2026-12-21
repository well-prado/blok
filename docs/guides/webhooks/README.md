# Webhooks

## Receiving a webhook

A provider (a PSP, GitHub, Stripe) calls one of your routes. The route must check that the call is
authentic and fresh, and handle each event once even when the provider delivers it twice. The
[example](example/) does all three with built-in nodes:

```json
"steps": [
  { "name": "body", "node": "json/stringify@1", "inputs": { "value": "${request.body}" } },
  { "name": "signed", "node": "webhook/verify@1", "connect": { "key": "payments-webhook" },
    "inputs": { "payload": "${body.text}", "headers": "${request.headers}" } },
  { "fail": "invalid_signature", "message": "The signature does not match.", "if": "${signed.valid} == false" },
  { "transaction": "record", "steps": [
    { "name": "seen", "node": "once/claim@1", "inputs": { "key": "payments:${signed.id}" } },
    { "name": "saved", "node": "db/write@1", "if": "${seen.first}",
      "inputs": { "query": "events/record", "params": { "id": "${signed.id}", "type": "${request.body.type}" }, "expect": 1 } }
  ] }
]
```

- **`webhook/verify@1`** checks a [Standard Webhooks](https://www.standardwebhooks.com) signature
  (`webhook-id`, `webhook-timestamp`, `webhook-signature`; Svix's `svix-*` too) or, with
  `"scheme": "hmac"`, a PSP's own HMAC (`algorithm`, `encoding`, `prefix: "sha256="`). It refuses a
  timestamp more than `tolerance` seconds (300) away and compares in constant time. The secret
  is the `secret` field of the step's `key` connection (old secrets in `previous` during a
  rotation); it never comes from the request or the environment.
- **`once/claim@1`** in the same `transaction` as the write marks the event done only if the write
  commits, so a retried delivery is answered 200 without doing the work twice.
- Answer quickly: put slow work on a queue (`queue/enqueue@1` in the same transaction; see
  [queues](../queues/README.md)).

> **Raw body.** A signature covers the bytes the provider sent. A workflow reads a JSON body as
> `${request.body}`, already parsed, and `json/stringify@1` writes it back compact with sorted
> keys, so the check passes only for providers that send exactly that form (the example's test
> does). Until the http trigger exposes the raw body, verify such a provider in a node that
> receives the body as text (send it as `text/plain`), or ask for a canonical signing mode.

```bash
cd docs/guides/webhooks/example
blokctl connection add secret --name payments-webhook --field secret=whsec_c2VjcmV0LWZvci10aGUtZ3VpZGU=
blokctl check && blokctl dev
```

## Sending webhooks

Your app calling your customers' URLs, signed, with retries and a delivery log, is the
`@blok/webhooks` block:

```bash
blokctl add block @blok/webhooks --db sql
```

It ejects `webhooks/deliver@1` and `POST /webhooks/deliver`. To sign a single call yourself,
`webhook/sign@1` gives the Standard Webhooks headers for `http/request@1`.
