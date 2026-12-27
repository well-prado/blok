# ADR 0080: A form from the body's schema

Status: accepted (2026-12-26). Issue: BLOK-428. Builds on ADR 0028 (idempotency) and ADR 0030 (redaction).

## Context

A flow that starts with a person needed a page app or an outside form service, for a page whose content the route's `body` schema already
says: which fields, which are required, which values they take.

## Decision

- **`form` is a part of the http trigger, beside `body`.** The host serves its page at `GET` on the same path. It adds no workflow, so there is
  no second copy of the fields to keep in step.
- **What the page sends is an ordinary request.** It passes the same checks as any other: origin, `auth`, limits, size, schema, the workflow. The
  form only prepares it (an empty input is a value not given) and draws the answer. A program that posts JSON sees no difference; who gets a
  page is a request with a form's content type that accepts `text/html`.
- **No JavaScript.** Errors come back as a new page with a summary (`role="alert"`) that links to each field, which then names its error with
  `aria-describedby`. The policy of the page (`default-src 'none'`) lets no script run, except the captcha's.
- **A form sent twice counts once, through `idempotency`.** Each page carries a random key that becomes the `Idempotency-Key`. A route with no
  `idempotency` gets one for 24 hours. A second request that comes while the first runs waits up to 20 seconds for its answer, since a browser
  shows the answer of the last one.
- **The captcha is a step** (`captcha/verify@1`), not a hidden check of the host: it needs a secret and an outside call, which are what steps,
  connections and errors are for. `${request.captcha}` is empty when nobody answered, and `check` refuses a captcha no step reads.
- **Several steps are several forms** joined by the workflow's `wait` and `run/signal@1`, not a wizard of the host's own with a state of its own.
- **Little to configure:** texts, order, language, one color, a logo.

## Consequences

- JSON schema has no order for properties, so the page takes it from `fields`, else from `required`.
- The host's own words exist in two languages. Another one is a table in `form_page.rs`.
- A route with a form always writes an idempotency record, so its runs are kept in the journal.
- The run id in a second step's address is not a secret. The guide says so.

## Addendum (2026-12-27): a node may say the questions (BLOK-664)

A survey whose questions sit in a table, or a page whose fields an earlier step of a run decided, had no way to be a form: the schema is in the
workflow's file. `form.from` names a node that is called with `{ params, query }` when the page opens and again when it is sent, and gives the `form`
and the `body` schema, or says to wait, to go elsewhere, or a text.

- **A node, not a template in `fields`**: the fields and their schema must agree, and one answer gives both.
- **It only reads**, like the node of `auth.verify`, because it runs before the workflow and outside any run.
- **It is asked again on the way back**, so what is sent is checked by what is asked now, not by what the page says it was asked.
- **The waiting page reloads itself with a `Refresh` header**, more slowly the longer it waits, and stops after 150 looks: no script, and no page that
  asks for ever.
