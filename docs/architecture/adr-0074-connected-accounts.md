# ADR 0074: Connected accounts: BLOK gets and renews the token

- Status: Accepted
- Date: 2026-12-26
- Issue: BLOK-414 (with BLOK-415, the stored connections, and CAT-99, what each catalog connector says)
- Guide: [connected-accounts.md](../guides/connected-accounts.md)

## Context

Google, Microsoft, Slack, HubSpot, Salesforce and most others give an app an access token that ends
within an hour and a refresh token to get the next one. A catalog Node asks for `accessToken` and
its description says "the app renews it", so every app wrote the same workflow: a sign-in route, a
callback, a table with sealed tokens, a cron that renews them. The hard parts were left to each
author: two replicas renewing at once lose the account where refresh tokens work once, a withdrawn
consent retried for ever, a refresh token in a log.

## Decision

An **account** is a connection the host keeps alive. blok.json says how, the Node reads the same
`ctx.connections.<name>.accessToken` it always did, and nothing in a workflow changes.

```json
{ "connections": { "accounts": { "gmail": {
  "client": "google-app",
  "authorizeUrl": "https://accounts.google.com/o/oauth2/v2/auth",
  "tokenUrl": "https://oauth2.googleapis.com/token",
  "scopes": ["https://www.googleapis.com/auth/gmail.send"],
  "authorizeParams": { "access_type": "offline", "prompt": "consent" }
} } } }
```

1. **Declared in blok.json, connected in the database.** The declaration holds no secret and goes
   through review like code. The OAuth client's id and secret are an ordinary connection (`client`),
   in whatever store the project uses. The tokens are rows of the project's database
   (`blok_accounts`, host migration 29), sealed under `BLOK_SECRETS_KEY` and bound to their row and
   generation, so accounts work beside `env`, `db` and `cloud` alike.
2. **Three grants.** `authorization_code` with PKCE S256 and a `state` good once and for ten minutes
   (only its hash is stored); `client_credentials`; `jwt_bearer`, a Google service account. The last
   two need nobody and connect themselves at their first use.
3. **A token is renewed before it ends**: five minutes before, or at three quarters of a shorter
   life, by the first step that needs it. In one process one step asks and the others wait. Between
   replicas a lease in the row does the same (45 s, more than a token request may take), and every
   write names the generation it read, so a slow renewal never undoes a newer sign-in.
4. **What went wrong decides what happens next.** The provider says the grant is over
   (`invalid_grant` and its kin): the account is `needs_reconnect`, no request goes out for it
   again, and steps fail with `account_needs_reconnect`, never retried. The provider is away: the
   token at hand serves until its last ten seconds, tries are spaced from 5 s to 5 min, and a step
   left without a token fails with the retryable `account_unavailable` and the wait. The provider
   refuses the client: the same with 1 min to 1 h, not retryable.
5. **A service's refusal is a hint.** A Node that fails with `unauthorized` has its account renewed
   at once, at most once a minute. A consent withdrawn at noon shows at noon, not when the token
   would have ended.
6. **An account nobody uses is renewed once a week** by `serve --workers`: Microsoft's and Google's
   refresh tokens end when unused.
7. **The callback is `/.well-known/blok/oauth/callback`**, outside `/__blok`, which `dev` and BLOK
   Cloud's front refuse to outside callers. It needs no session: the `state` says which sign-in it
   ends. Its page runs no script, is not stored and sends no referrer.
8. **The refresh token never reaches a Node, a log, the journal or the Studio.** The Studio's API
   (`/__blok/api/v1/connections`) and `blokctl connection status` give names, states, times and
   scopes.

9. **A service with no refresh token (BLOK-475).** Meta trades a token of an hour for one of 60 days
   (`exchange`), renews an Instagram token with itself (`renew`), and keeps a Page's token in a list
   the person picks from (`choose`). These are requests written in blok.json, with GET as Meta
   documents them, and no provider has code of its own. A token that renews itself is worth nothing
   once it ended, so BLOK renews it at half its life, and asks nothing with an ended one. With one
   item in the list BLOK takes it. With more it shows a page with a button for each, and nothing is
   connected until the person picks: what came back waits sealed in the sign-in's row, for ten
   minutes, under a `state` of its own.

## Considered

- *A block, `@blok/oauth`.* The renewal must happen between the step and its connection, where only
  the host is; a block would leave each Node to ask for its token.
- *A lock held during the request* (`SELECT .. FOR UPDATE`): a slow provider would keep a database
  connection for its whole answer. The lease is a short write before and one after.
- *Renewing on a clock instead of on use.* It needs workers running, and an app asleep on BLOK Cloud
  has none. Use renews; the clock only keeps idle accounts alive.

## Consequences

- An app with accounts needs its database and `BLOK_SECRETS_KEY`. Losing the key means connecting
  each account again ([connection-stores.md](connection-stores.md), "When the key is lost").
- If a provider with one-use refresh tokens answers and the answer is lost on the way (the process
  dies, the network drops), the account may need a person again. Most providers accept the last
  refresh token for a short while; BLOK keeps it and tries it.
- One account per name. An app whose customers each connect their own account keeps those tokens in
  its rows (ADR 0068) and renews them itself for now.
