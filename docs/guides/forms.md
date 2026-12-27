# Forms

A route that takes a body can serve the page that asks for it. Give its `http` trigger a `form` beside the `body` schema, and a browser that opens
the same path gets a form: one input per property, the errors beside their fields, and your text when it worked. It needs no page of yours, no
client build and no JavaScript.

Use it for a contact form, a sign-up, an internal request. For an app with screens of its own, write [pages](README.md) instead.

## Example: a contact form

```bash guide-test
blokctl init contact --runtimes runtime.nodejs
cd contact
mkdir -p migrations queries/messages workflows/v1/messages/send
```

```sql file=migrations/0001_messages.sql
CREATE TABLE messages (id TEXT PRIMARY KEY, email TEXT NOT NULL, topic TEXT NOT NULL, text TEXT NOT NULL);
```

```sql file=queries/messages/add.sql
INSERT INTO messages (id, email, topic, text) VALUES (:id, :email, :topic, :text) RETURNING id
```

```json file=workflows/v1/messages/send/send.json
{
  "$schema": "../../../../.blok/project-workflow.schema.json",
  "name": "messages/send",
  "description": "Keeps a message from the contact form.",
  "version": "1.0.0",
  "trigger": {
    "http": {
      "method": "POST",
      "path": "/messages",
      "auth": { "mode": "public" },
      "rateLimit": { "limit": 10, "per": "1m" },
      "errors": { "random_unavailable": 503 },
      "body": {
        "type": "object",
        "additionalProperties": false,
        "required": ["email", "topic", "text"],
        "properties": {
          "email": { "type": "string", "format": "email" },
          "topic": { "type": "string", "enum": ["order", "other"] },
          "text": { "type": "string", "minLength": 10, "maxLength": 2000 }
        }
      },
      "form": {
        "title": "Talk to us",
        "intro": "We answer within a day.",
        "submit": "Send message",
        "color": "#0a7d4f",
        "done": { "title": "Thank you", "text": "We will answer at {{email}}." },
        "fields": [
          { "name": "email", "label": "Your e-mail" },
          { "name": "topic", "label": "What is it about?", "options": { "order": "An order", "other": "Something else" } },
          { "name": "text", "label": "Your message" }
        ]
      }
    }
  },
  "steps": [
    { "name": "id", "node": "id/uuid@1", "inputs": {} },
    {
      "name": "kept",
      "node": "db/write@1",
      "inputs": {
        "query": "messages/add",
        "params": {
          "id": "${id.id}",
          "email": "${request.body.email}",
          "topic": "${request.body.topic}",
          "text": "${request.body.text}"
        }
      }
    }
  ],
  "result": { "id": "${kept.rows.0.id}", "email": "${request.body.email}" }
}
```

Open `http://127.0.0.1:3000/messages` in a browser. Here `curl` does what a browser does:

```bash guide-test
blokctl check
blokctl dev --port 3000 > dev.log 2>&1 &
until curl -sf http://127.0.0.1:3000/health > /dev/null; do sleep 0.2; done

curl -s http://127.0.0.1:3000/messages > page.html
grep -q '<h1>Talk to us</h1>' page.html

browser() { curl -s http://127.0.0.1:3000/messages -H 'accept: text/html' "$@"; }

# A wrong answer: the same page, with what was written and what is wrong with it.
browser -d email=ana -d topic=order --data-urlencode 'text=Where is my order?' > wrong.html
grep -q 'Write a whole e-mail address' wrong.html
grep -q 'Where is my order?' wrong.html

browser -d email=ana@example.com -d topic=order --data-urlencode 'text=Where is my order?' > done.html
grep -q 'We will answer at ana@example.com.' done.html
kill %1
```

A program that posts JSON to the same path gets the JSON answers it always got.

## What each property becomes

| In the `body` schema | On the page |
|---|---|
| `string`; with `format` `email`, `uri`, `date` or `password` | One line, with the phone's right keyboard |
| `string` with `maxLength` over 200 | A box of several lines |
| `integer`, `number` | A number, with `minimum` and `maximum` |
| `boolean`; with `"const": true` | A box to tick; one that must be ticked |
| `enum` | Buttons to choose one, or a list past six values |
| `array` of an `enum` | Boxes to tick any |
| an object with `base64` (`{ filename, contentType, size, base64 }`), or an array of them | A file, or several. `contentType`'s `enum` says which types, `size`'s `maximum` how large |

`blokctl check` says when a property is none of these. Without `fields`, the page asks for every property: the required ones first, as `required` orders
them, then the others by name. `fields` chooses, orders and words them; a `description` in the schema is the help under a question.

An input left empty is a value not given: it is left out, or `null` where the schema takes one. A box not ticked is `false`.

## After it is sent

- `"done": "Thank you."` is the text to show. As an object it has a `title` and a `text`, and `{{name}}` reads that field of the `result`. One that ends up empty keeps the page's own words.
- `"done": { "goTo": "/thanks/{{id}}" }` goes to another path of the app.
- A workflow that ends in a `redirect` or a page of its own keeps it.
- **An error of the workflow shows its message** with its status from `errors`. Write the messages for people. Under a field: a `fail` entry with
  `"field": "email"`. The text of an error 500 stays in the log.

## The same rules hold

- **`auth`**: a form behind `"mode": "required"` is shown only to who is signed in. Others get a page that says so or, in a [page app](auth.md), go to
  its sign-in page (blok.json `inertia.login`).
- **`rateLimit` and `maxBodyBytes`**: what is sent counts and is measured. Opening the page does not spend the route's limit.
- **A form sent twice counts once.** Each page carries a key of its own; a double click or a reload gets the first answer. That is the route's
  `idempotency`, kept for 24 hours; set your own to change it.

## Against robots

Make an account at Cloudflare Turnstile or hCaptcha. The site key goes in the form, and the first step checks what the person answered:

```json
{
  "form": { "title": "Talk to us", "captcha": { "provider": "turnstile", "siteKey": "0x4AAA..." } }
}
```

```json
{ "name": "person", "node": "captcha/verify@1", "inputs": { "token": "${request.captcha}" }, "connect": { "captcha": "captcha" } }
```

`blokctl connection add captcha --name captcha --field secret=...` keeps the secret key. Map `captcha_refused` to 422 and `captcha_unavailable` to 503 in
the trigger's `errors`. `blokctl check` refuses a captcha that no step reads. A captcha is the one part of a form that needs JavaScript, and the page
says so to who has it off. It also refuses programs that post JSON, so leave a route they use without one.

## More than one step

Each step is a form of its own, and the run waits between them:

1. The first workflow keeps its answers and then has a `wait` (`{ "event": "papers", "timeout": "2d" }`). Its caller gets the run's id at once, so
   `"done": { "goTo": "/apply/{{runId}}/papers" }` opens the next form.
2. The second workflow answers `/apply/:run/papers`. Its step is `run/signal@1` with `"run": "${request.params.run}"`, `"name": "papers"` and the
   fields as `payload`. The first run goes on with `${papers.payload}`.

Who has the address of a step can fill it. Ask for a sign-in, or do not show there what an earlier step was told.

## Questions only known when the page opens

`"from"` names a node that says what to ask each time, in place of the `body`: questions kept in a table, or that a run chose for this person.

```json
{ "path": "/survey/:run", "form": { "title": "Survey", "from": "survey/page@1" } }
```

The node gets `{ params, query }`, only reads (`effects` of `db.read` or `kv.read`) and returns one of:

| It returns | The page |
|---|---|
| `{ "form": { "title", "fields", "done", .. }, "body": {..} }` | Asks these questions. `form` has the keys of a trigger's `form` and wins over them; `body` is the schema |
| `{ "wait": true }` | Says it goes on by itself, and looks again for some ten minutes: the run is still preparing the next form |
| `{ "goTo": "/survey/next" }` | Goes to that path of the app |
| `{ "said": { "title", "text" } }` | Says this and asks nothing |

An error the node declares shows its message, with status 404. The node is asked again when the form is sent, so the answers are checked against the same
questions, and when it asks nothing by then the workflow does not run: a browser sees the page, a program gets 409 `no_form`. OpenAPI cannot know the
fields of such a route.

## How it looks

`lang` (`en` or `pt-BR`) is the language of the page's own texts, `color` the button's (`#rrggbb`; the page picks a readable text for it) and `logo` a
path of the app or an `https://` address. blok.json says them once for every form:

```json
{ "defaults": { "form": { "lang": "pt-BR", "color": "#0a7d4f", "logo": "/logo.svg" } } }
```

The page follows the person's light or dark mode. Its colors, type and layout are not yours to change: past that, write a page.

## Pitfalls

- **A `GET` of yours on the same path** is refused by `check`: the form is there.
- **A file is gone when the page comes back with an error.** No page can fill a file input; it asks for the file again.
- **A body over `maxBodyBytes` is not read**, so that page comes back empty. The page says the limit under each file.
- **`accept`, `signature`, `lines`, `frames`, `live`, `stream` and `auth.verify`** do not go with a form: no browser's form can use them.
