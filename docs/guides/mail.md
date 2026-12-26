# Sending e-mail

`@blok/mail` sends transactional e-mail (a welcome, a receipt, a password reset)
through [Resend](https://resend.com) or SMTP. In development, without an API
key, it writes each message to `.blok/mail-outbox/` as an `.eml` file instead,
so you can read what would have been sent.

## Commands and files

```bash
blokctl add block @blok/mail --db resend    # or --db smtp
blokctl connection add resend --name mail --field apiKey=re_... --field from=hello@yourapp.com
```

| Path | What it is |
|---|---|
| `nodes/v2/mail/send/` | `mail/send-template@2`: `{ to, subject, template }` in, `{ messageId }` out, with its test file. |
| `nodes/v1/mail/send/` | `mail/send-template@1`, for the workflows that call it already: any failure to send is an undeclared error, never tried again. |
| `workflows/v1/mail/send/send.json` | `POST /mail/send`, an admin-only route to send any message. |
| `blocks/mail.block.json` | What was ejected, for `blokctl upgrade`. |

The node reads its credentials from the `mail` connection (`apiKey`, `from`),
never from environment variables.

## Example: a contact form that e-mails support

```bash guide-test
blokctl init site --runtimes runtime.nodejs
cd site
blokctl add block @blok/mail --db resend
```

Your own workflow calls the block's node like any other step. This route is
public, so it validates the body and is rate limited:

```json file=workflows/v1/contact/contact.json
{
  "$schema": "../../../.blok/project-workflow.schema.json",
  "name": "Contact",
  "description": "Forwards a contact-form message to support.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/contact",
      "status": 202,
      "rateLimit": { "limit": 5, "per": "1m", "by": "ip" },
      "body": {
        "type": "object",
        "properties": {
          "email": { "type": "string", "pattern": "^[^@\\s]+@[^@\\s]+\\.[^@\\s]+$" },
          "topic": { "type": "string", "minLength": 1, "maxLength": 120 }
        },
        "required": ["email", "topic"],
        "additionalProperties": false
      },
      "errors": {
        "invalid_input": 400, "mail_not_configured": 503, "unauthorized": 502, "provider_rejected": 502,
        "quota_exceeded": 503, "rate_limited": 503, "upstream_unavailable": 503, "maybe_sent": 502
      }
    }
  },
  "steps": [
    {
      "name": "mail",
      "node": "mail/send-template@2",
      "inputs": { "to": "support@example.com", "subject": "Contact: ${request.body.topic}", "template": "contact" },
      "connect": { "mail": "mail" }
    }
  ],
  "result": { "sent": true }
}
```

Check it, run the block's tests, then send a message:

```bash guide-test
blokctl check
blokctl test mail/send-template@2

blokctl dev --port 3000 > dev.log 2>&1 &
curl -s --retry 30 --retry-connrefused --retry-delay 1 http://127.0.0.1:3000/health

curl -s -X POST http://127.0.0.1:3000/contact -H 'content-type: application/json' \
  -d '{"email": "ana@example.com", "topic": "Billing question"}'
grep -l 'Subject: Contact: Billing question' .blok/mail-outbox/*.eml

test "$(curl -s -o /dev/null -w '%{http_code}' -X POST http://127.0.0.1:3000/contact \
  -H 'content-type: application/json' -d '{"email": "not an address", "topic": "x"}')" = 422
kill %1
```

## Going to production

Add the connection with a real key, and the node sends through the Resend API:

```bash guide-test
blokctl connection add resend --name mail --field apiKey=re_test_123 --field from=hello@example.com
blokctl connection list | grep mail
```

On BLOK Cloud the connection comes from `.blok/connections.cloud.secret.json`
(see the [deploy guide](deploy.md)).

### Over SMTP

With `--db smtp` the same node talks to any SMTP server (Amazon SES, Postmark, your own Postfix). The
client is ejected with it, `nodes/v2/mail/send/smtp.mjs`, and needs no package:

```bash
blokctl add block @blok/mail --db smtp
blokctl connection add smtp --name mail --field host=smtp.example.com --field port=587 \
  --field user=apikey --field password=... --field from=hello@example.com
```

| Field | What it does |
|---|---|
| `host`, `port` | The server. The port is 587 when absent, 465 with `secure`. |
| `user`, `password` | The login, sent only once the connection is encrypted (a loopback server aside). Leave both out for a relay that takes none. |
| `secure` | `true` for TLS from the first byte (port 465). Without it the connection upgrades with STARTTLS when the server offers it. |
| `ca` | The PEM of a private certificate authority. A certificate that does not verify is refused. |
| `from` | The sender. |

### When a mail fails

`mail/send-template@2` says why, and a durable run tries again by itself only when that mails nobody twice:

| Error | What happened | Tried again |
|---|---|---|
| `upstream_unavailable` | The provider did not answer, or said "not now" (an SMTP 4xx, such as a greylist). | Yes |
| `rate_limited` | Resend's 429, after the time it asks for. | Yes |
| `quota_exceeded` | Resend's daily or monthly quota is used up. | No |
| `unauthorized` | The key or the login was refused, or the server offers no encryption to send the login over. | No |
| `provider_rejected` | The provider refused this mail, sender or recipient. | No |
| `maybe_sent` | SMTP only: the connection broke after the body went out, or an earlier start of the step was interrupted. | No |

SMTP has no idempotency key and no way to ask what was delivered, so after `maybe_sent` someone decides
whether to resend. Every other error means that nothing was sent, or that Resend, which takes the step's
key, sends the mail once however often it is asked.

## Send from a queue, not from the request

An e-mail provider can be slow or down. For anything but a quick
notification, queue a job and send from the queue's workflow, which retries on
failure: see the [queues guide](queues.md). `@blok/notifications` goes further:
it picks channels (in-app, e-mail, SMS, push) by each user's preferences.

## Pitfalls

- **The outbox is for development.** `blokctl dev` and `run` write `.eml` files
  when the `mail` connection has no `apiKey` (or `host`, with SMTP); `blokctl serve` refuses instead,
  failing the step with `mail_not_configured` (give it a status in the trigger's
  `errors`, as above), and `blokctl test` writes nothing.
- **The block's node puts `subject` and `template` in a simple HTML body.** For a
  real layout, render one with `render/template@1` (`templates/<name>.html`,
  escaped) and change the ejected handler to send it; the code is yours.
- **Never build an address or subject from unchecked input.** Validate the body
  with a `body` schema, as above. BLOK checks `pattern`, lengths, types and
  `"format"` (`email`, `uuid`, `date`, `date-time`, `time`, `uri`).
- **Rate-limit public routes that send mail**, or they become a spam relay.

## Reference

- [ADR 0044: blocks v2](../architecture/adr-0044-blocks-v2.md),
  [security model](../history/architecture/security-model.md)
- [CLI reference](../reference/cli.md), [workflow reference](../reference/workflow.md),
  [node test files](../reference/node-test.md), [versioning](../releases/versioning.md)
