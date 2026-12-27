# Asking a person

A workflow can stop and wait for somebody: a manager approves a refund, a customer fills a form, a reviewer writes what to change. `@blok/approvals` is
that as one step. The run sleeps in the database while it waits, so a deploy or a restart loses nothing.

## Commands and files

```bash
blokctl add block @blok/mail --db resend
blokctl add block @blok/approvals --db sql
```

| Path | What it is |
|---|---|
| `workflows/approvals/ask@1` | The step you call. It asks, waits, reminds and answers how it ended. |
| `workflows/approvals/deliver-email@1` | Sends the e-mail, with a link that is that person's alone. |
| `GET` and `POST /approvals/:id` | The page the link opens, and where it sends the answer. |
| `GET /approvals`, `POST /approvals/:id/decision` | The same for a signed-in user, for a list in your own app. |
| `GET /approvals/history` | The trail as CSV, for admins. |
| `templates/approvals/` | The page and the e-mail. They are yours to translate and restyle. |

Set `BLOK_PUBLIC_APP_URL` to the address of the app: the links start with it. Waiting needs `blokctl serve --workers`.

## Example: a refund over R$ 500 needs a manager

```bash guide-test
blokctl init refunds --runtimes runtime.nodejs
cd refunds
blokctl add block @blok/mail --db resend
blokctl add block @blok/approvals --db sql
mkdir -p migrations queries/refunds workflows/v1/refunds/create workflows/v1/refunds/list
```

```sql file=migrations/0002_refunds.sql
CREATE TABLE refunds (order_id TEXT PRIMARY KEY, cents INTEGER NOT NULL, approved_by TEXT);
```

```sql file=queries/refunds/add.sql
INSERT INTO refunds (order_id, cents, approved_by) VALUES (:order, :cents, :by)
```

```sql file=queries/refunds/list.sql
SELECT order_id, cents, approved_by FROM refunds ORDER BY order_id
```

A big refund asks first, and is written only if it comes back approved. A small one is written at once:

```json file=workflows/v1/refunds/create/create.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "refunds/create",
  "description": "Refunds an order; one over R$ 500 waits for a manager.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/refunds",
      "auth": { "mode": "required" },
      "body": {
        "type": "object",
        "required": ["order", "cents"],
        "properties": { "order": { "type": "string" }, "cents": { "type": "integer", "minimum": 1 } }
      },
      "errors": { "invalid_input": 400, "not_found": 500, "still_open": 500, "refund_refused": 409, "sql_constraint_failed": 409 }
    }
  },
  "steps": [
    {
      "conditions": [
        {
          "if": "${request.body.cents} > 50000",
          "steps": [
            {
              "name": "manager",
              "node": "workflows/approvals/ask@1",
              "inputs": {
                "title": "Refund order ${request.body.order}?",
                "details": "${request.body.cents} cents, asked by ${auth.subject}.",
                "requestedBy": "${auth.subject}",
                "approvers": [{ "id": "ana", "name": "Ana", "email": "ana@example.com" }],
                "expiresIn": "2d",
                "remindAfter": "1d",
                "onExpire": "refuse"
              }
            },
            { "fail": "refund_refused", "message": "The refund was not approved.", "if": "${manager.approved} == false" },
            {
              "name": "refunded",
              "node": "db/write@1",
              "inputs": {
                "query": "refunds/add",
                "params": { "order": "${request.body.order}", "cents": "${request.body.cents}", "by": "${manager.by}" }
              }
            }
          ]
        },
        {
          "else": [
            {
              "name": "refunded",
              "node": "db/write@1",
              "inputs": {
                "query": "refunds/add",
                "params": { "order": "${request.body.order}", "cents": "${request.body.cents}", "by": null }
              }
            }
          ]
        }
      ]
    }
  ],
  "result": { "refunded": true }
}
```

```json file=workflows/v1/refunds/list/list.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "refunds/list",
  "description": "Lists the refunds.",
  "version": "1.0.0",
  "trigger": { "http": { "method": "GET", "path": "/refunds" } },
  "steps": [{ "name": "found", "node": "db/query@1", "inputs": { "query": "refunds/list" } }],
  "result": "${found.rows}"
}
```

Without a mail key, `dev` writes each e-mail to `.blok/mail-outbox/`:

```bash guide-test
export BLOK_PUBLIC_APP_URL=http://127.0.0.1:3000
blokctl check
blokctl dev --port 3000 --workers > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done

curl -sf http://127.0.0.1:3000/refunds -H 'authorization: Bearer dev:rui' \
  -H 'content-type: application/json' -d '{"order":"A7","cents":90000}'
for i in $(seq 100); do ls .blok/mail-outbox/*.eml > /dev/null 2>&1 && break; sleep 0.1; done
```

The first request answers `202`: the run waits. Ana's e-mail has her link. Opening it answers nothing, since mail scanners open links too; the button does:

```bash guide-test
link=$(python3 -c "
import email, email.policy, glob, html, re
mail = email.message_from_bytes(open(glob.glob('.blok/mail-outbox/*.eml')[0], 'rb').read(), policy=email.policy.default)
print(html.unescape(re.search(r'href=\"([^\"]+)', mail.get_body(('html',)).get_content()).group(1)))")
curl -sf "$link" | grep 'Refund order A7?'
test "$(curl -sf http://127.0.0.1:3000/refunds)" = "[]"

curl -sf "${link%%\?*}" --data-urlencode "token=${link##*token=}" -d decision=approve | grep 'Approved by Ana.'
for i in $(seq 100); do
  if curl -sf http://127.0.0.1:3000/refunds | grep -q '"approved_by":"ana"'; then break; fi
  sleep 0.1
done
curl -sf http://127.0.0.1:3000/refunds | grep '"approved_by":"ana"'
kill %1
```

## What the step takes

| Input | |
|---|---|
| `title`, `details` | What is asked. |
| `kind` | `decision` (approve or refuse, the default), `text` or `form`. |
| `form` | For a form: `[{ "name", "label"?, "type"?, "required"?, "options"? }]`; types `text`, `textarea`, `email`, `number`, `date`, `select`, `checkbox`. |
| `approvers` | `[{ "id", "name"?, "email"?, "slack"?, "telegram"?, "whatsapp"? }]`. Each is asked on every address given. Only they can answer. |
| `channels` | Only these channels, such as `["slack"]`. |
| `expiresIn` | How long it stays open: `"30m"`, `"4h"`, `"3d"`. |
| `remindAfter` | Ask once more after this long. |
| `onExpire` | With no answer in time: `expire` (the default), `refuse`, `approve`, or `reassign` to `escalateTo`, who get as long again. |
| `requestedBy` | Shown to the approvers and kept in the trail. |

It answers `{ id, outcome, approved, by, byName, via, at, comment, answer }`. `outcome` is `approved`, `refused`, `answered` or `expired`, so a workflow can take
another path for each. `answer` is the text, or the form's values by name. `by` is the id of who answered, null when the clock decided.

## Slack, Telegram and WhatsApp

A recipe of the catalog adds each one, with its buttons:

```bash
blokctl add recipe approvals-slack       # or approvals-telegram, approvals-whatsapp
```

Then give the approvers their address there: `{ "id": "ana", "slack": "U0123ABCD" }`. The person presses Approve or Refuse in the chat; the message has a link too,
which is where a text or a form is filled. The recipe checks the service's signature, and only the person asked can press. Its steps print what to set up.

To ask a whole Slack channel or Telegram group, give its id as the address: `{ "id": "refunds", "name": "#refunds", "slack": "C0123ABCD" }`. Anybody in it answers for it, and the
trail keeps who pressed. Whoever sees the message can also use its link, so do this only where every member may decide.

For another service, each channel is a queue: `approvals-email`, `approvals-slack`, `approvals-telegram`, `approvals-whatsapp`. The job has `id`, `kind` (`sent` or
`reminded`), `approverId`, `name`, `to`, `token`, `title`, `details`, `question`, `requestedBy` and `until`. When a button calls back, check the service's signature,
then run `workflows/approvals/press@1` with `id`, `via`, `address` (who pressed it), `place` (the channel or group, when there is one) and `decision`. It wakes the run and answers the text to show.

## Pitfalls

- **Whoever has the link answers as that person.** Send it to them alone, never to a group, unless the group is who you ask. For more certainty, leave the addresses out and let them answer signed in.
- **An address on a channel the app does not have waits in its queue.** `blokctl queue ls` shows it.
- **The first answer decides.** Two people who press at once are one answer and one "already answered". Ask twice in a row when two must agree.
- **A run that fails or is stopped withdraws its question.** The link then says it is no longer needed.
- **Waiting without this block:** `{ "name": "paid", "wait": { "event": "paid", "timeout": "3d", "onTimeout": "continue" } }` waits for any
  signal and goes on with `${paid.timedOut}` true, instead of failing with `wait_timeout`.
